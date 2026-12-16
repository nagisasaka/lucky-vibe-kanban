// Real consultation requests on a disposable instance. The source DB is read-only.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";

import { isolatedEnvironment } from "../server/fixtures/issue-comments-env.mjs";
import { seedGraphFixture } from "./graph-fixture.mjs";

const [binary, source, project, output] = process.argv.slice(2);
assert.ok(binary && source && project && output,
  "Usage: node tests/kanban/graph-consultation.mjs SERVER SOURCE_DB PROJECT OUTPUT");
const root = process.cwd();
await mkdir(output, { recursive: true });
const instance = await mkdtemp(resolve(output, "kanban-graph-fixture-"));
const env = isolatedEnvironment(process.env, instance, root);
const fixtureBin = resolve(instance, "bin");
await mkdir(fixtureBin);
for (const executable of ["codex", "claude"])
  await writeFile(resolve(fixtureBin, executable), "#!/bin/sh\nexit 1\n", { mode: 0o700 });
env.PATH = `${fixtureBin}:${env.PATH}`;
const server = spawn(resolve(binary), [], { cwd: root, env, stdio: "ignore" });
const childClosed = once(server, "close");
const uuid = (id) => Buffer.from(id.replaceAll("-", ""), "hex");

try {
  let base;
  for (let i = 0; i < 120; i++) {
    assert.equal(server.exitCode, null, "Disposable server exited");
    try {
      const port = JSON.parse(await readFile(resolve(instance, "ports/vibe-kanban.port")));
      const origin = `http://127.0.0.1:${port.main_port}`;
      if ((await fetch(origin + "/api/info")).ok) {
        base = origin;
        break;
      }
    } catch {}
    await sleep(250);
  }
  assert.ok(base);
  const dbPath = resolve(instance, "data/db.v2.sqlite");
  seedGraphFixture(source, dbPath, project);
  const repository = resolve(instance, "example-repo");
  const git = (...args) => execFileSync("git", args, { cwd: repository, encoding: "utf8" });
  await mkdir(repository);
  git("init", "-q", "-b", "main");
  await writeFile(resolve(repository, "README.md"), "Isolated graph consultation fixture\n");
  git("add", "README.md");
  git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "Seed");
  const revision = git("rev-parse", "HEAD").trim();
  const db = new DatabaseSync(dbPath);
  try {
    const repoId = randomUUID();
    const repo = uuid(repoId);
    db.prepare("INSERT INTO repos(id, path, name, display_name, default_target_branch) VALUES (?,?,?,?,?)")
      .run(repo, repository, "example-repo", "Example repo", "main");

    const route = `/api/projects/${project}/graph-consultation`;
    async function api(path, body, status = 200) {
      const response = await fetch(base + path, {
        method: body === undefined ? "GET" : "POST",
        headers: { "content-type": "application/json", "x-lvk-csrf": "local" },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      const result = await response.json();
      assert.equal(response.status, status, `${path}: ${result.message ?? ""}`);
      return response.ok ? result.data : result.error_data;
    }
    console.log("Backend revision", (await api("/api/info")).build_info?.revision);
    const graph = await api(`/api/projects/${project}/kanban-graph`);
    assert.ok(graph.issue_ids.length > 10);
    const count = (name) => db.prepare(`SELECT count(*) AS n FROM ${name}`).get().n;
    const issueCount = count("local_issues");
    assert.deepEqual(await api(route), { workspace_id: null });
    assert.equal(count("local_issues"), issueCount);
    const capture = {
      issue_ids: graph.issue_ids,
      origin: "population",
      heading: "Entire graph",
      anchor: null,
      focus: null,
      conditions: {},
      relationships: [],
      graph_revision: graph.revision,
      code_history_state: graph.code_history.state,
      code_history_revision: graph.code_history.revision,
    };
    await api(route, { capture: { ...capture, focus: randomUUID() } }, 409);
    assert.equal(count("local_issues"), issueCount);
    const preparationError = await api(route, { capture }, 400);
    assert.equal(preparationError?.code, "graph_consultation_working_location");
    assert.equal(count("local_issues"), issueCount);
    assert.equal(count("workspaces"), 0);
    assert.equal(count("sessions"), 0);
    assert.equal(count("agent_runs"), 0);
    db.prepare("INSERT INTO scratch(id, scratch_type, payload) VALUES (?,?,?)")
      .run(uuid(project), "PROJECT_REPO_DEFAULTS", JSON.stringify({
        type: "PROJECT_REPO_DEFAULTS",
        data: { repos: [{ repo_id: repoId, target_branch: "main" }], directory_path: null },
      }));
    const [first, duplicate] = await Promise.all([
      api(route, { capture }),
      api(route, { capture }),
    ]);
    assert.deepEqual(first, duplicate);
    assert.deepEqual(await api(route), { workspace_id: first.workspace_id });
    assert.equal(count("local_issues"), issueCount + 1);
    assert.equal(count("workspaces"), 1);
    assert.equal(count("sessions"), 0);
    assert.equal(count("agent_runs"), 0);

    const root = db.prepare("SELECT container_ref FROM workspaces WHERE id=?").get(uuid(first.workspace_id)).container_ref;
    const snapshotPath = (prepared) => {
      assert.deepEqual(Object.keys(prepared).sort(), ["graph_snapshot_id", "workspace_id"]);
      assert.match(prepared.graph_snapshot_id, /^[a-f0-9]{64}$/);
      return resolve(root, ".lvk/local/graph-consultation", prepared.graph_snapshot_id + ".json");
    };
    const path = snapshotPath(first);
    assert.ok(path.startsWith(instance + "/"), "Workspace must stay in the isolated instance");
    const fromFile = JSON.parse(await readFile(path, "utf8"));
    assert.deepEqual(fromFile.view_at_send.issue_ids, [...graph.issue_ids].sort());
    assert.equal(fromFile.issues.length, graph.issue_ids.length);
    assert.equal(fromFile.repositories[0].current_base_revision, revision);
    const empty = await api(route, {
      workspace_id: first.workspace_id,
      capture: { ...capture, origin: "filters", issue_ids: [], conditions: { q: "no results" } },
    });
    assert.equal(empty.workspace_id, first.workspace_id);
    assert.notEqual(snapshotPath(empty), path);
    assert.deepEqual(JSON.parse(await readFile(snapshotPath(empty), "utf8")).issues, []);
    assert.deepEqual(JSON.parse(await readFile(path, "utf8")), fromFile);
    assert.equal(count("agent_runs"), 0);
    console.log(`Consultation API passed: ${graph.issue_ids.length} IDs, empty set, immutable context, one normal Workspace, no automatic Run`);
  } finally {
    db.close();
  }
} finally {
  if (server.exitCode === null) server.kill("SIGTERM");
  await childClosed;
  await rm(instance, { recursive: true, force: true });
}
