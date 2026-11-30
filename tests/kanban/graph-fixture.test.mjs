import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { seedGraphFixture } from "./graph-fixture.mjs";

// Synthetic rows with the IDs explicitly recognized by the status migration.
const projectId = "2e066b19-db27-4b8a-943e-ea097aa601c3";
const uuid = (id) => Buffer.from(id.replaceAll("-", ""), "hex");
const project = uuid(projectId);
const done = uuid("07ebedbd-0153-4745-8433-616c5612835e");
const cancelled = uuid("e07a3c96-db2f-40e7-9c50-e8f671524573");
const custom = Buffer.alloc(16, 4);

function database(path, migrated) {
  const db = new DatabaseSync(path);
  db.exec(`
    CREATE TABLE projects (id BLOB PRIMARY KEY,name,key,issue_number_high_water);
    CREATE TABLE local_project_statuses (
      id BLOB PRIMARY KEY,project_id BLOB REFERENCES projects(id),name,color,sort_order,hidden,created_at
      ${migrated ? ", kind TEXT" : ""}
    );
    CREATE TABLE local_issues (
      id,project_id,issue_number,simple_id,status_id REFERENCES local_project_statuses(id),
      title,description,priority,sort_order,parent_issue_id,parent_issue_sort_order,created_at,updated_at,archived
    );
    CREATE TABLE local_tags (id BLOB PRIMARY KEY, project_id, name, color);
    CREATE TABLE local_issue_tags (id BLOB PRIMARY KEY, issue_id, tag_id);
    CREATE TABLE local_issue_relationships (id,issue_id,related_issue_id,relationship_type,created_at);
    CREATE TABLE issue_embedding_index (issue_id,content_hash,model_fingerprint);
    CREATE TABLE issue_embedding_chunks (issue_id,chunk_index,embedding);
  `);
  if (migrated)
    db.exec(
      "CREATE UNIQUE INDEX fixed_statuses ON local_project_statuses(project_id,kind) WHERE kind IS NOT NULL",
    );
  return db;
}

function fixture(t, sourceMigrated, targetMigrated) {
  const root = mkdtempSync(
    join(process.env.LVK_GRAPH_TEST_TMP ?? tmpdir(), "kanban-graph-fixture-"),
  );
  t.after(() => rmSync(root, { recursive: true, force: true }));
  mkdirSync(join(root, "data"));
  const source = join(root, "source.sqlite");
  const target = join(root, "data", "db.v2.sqlite");
  const input = database(source, sourceMigrated);
  input
    .prepare("INSERT INTO projects VALUES (?, 'Test', 'TEST', 1)")
    .run(project);
  const insert = input.prepare(
    `INSERT INTO local_project_statuses VALUES (?, ?, ?, ?, ?, ?, '2026-11-29'${sourceMigrated ? ", ?" : ""})`,
  );
  for (const [id, name, color, rank, hidden, kind] of [
    [done, "Done", "145 63% 42%", 400, 0, "done"],
    [cancelled, "Cancelled", "0 0% 50%", 500, 1, "cancelled"],
    [custom, "Custom rightmost", "0 0% 50%", 1000, 0, null],
  ]) {
    insert.run(
      id,
      project,
      name,
      color,
      rank,
      hidden,
      ...(sourceMigrated ? [kind] : []),
    );
  }
  input
    .prepare(
      "INSERT INTO local_issues (id,project_id,status_id,archived) VALUES (?,?,?,1)",
    )
    .run(Buffer.alloc(16, 5), project, cancelled);
  input.close();
  database(target, targetMigrated).close();
  return { source, target };
}

function verify({ source, target }, expectedKinds, migrationPath) {
  assert.equal(
    seedGraphFixture(source, target, projectId, migrationPath).total,
    1,
  );
  const output = new DatabaseSync(target, { readOnly: true });
  try {
    const rows = output
      .prepare(
        "SELECT lower(hex(id)) id, hidden, kind FROM local_project_statuses ORDER BY kind",
      )
      .all();
    assert.deepEqual(
      rows.map(({ kind }) => kind),
      expectedKinds,
    );
    assert.equal(
      rows.find(({ kind }) => kind === "done").id,
      done.toString("hex"),
    );
    assert.equal(
      rows.find(({ kind }) => kind === "cancelled").id,
      cancelled.toString("hex"),
    );
    assert.equal(rows.find(({ kind }) => kind === "cancelled").hidden, 1);
    assert.equal(
      rows.find(({ kind }) => kind === null).id,
      custom.toString("hex"),
    );
    assert.equal(
      output.prepare("SELECT archived FROM local_issues").get().archived,
      1,
    );
    assert.equal(
      output
        .prepare("SELECT lower(hex(status_id)) AS id FROM local_issues")
        .get().id,
      cancelled.toString("hex"),
    );
  } finally {
    output.close();
  }
}

test("copies an already migrated fixture with fixed kinds and custom columns intact", (t) => {
  verify(fixture(t, true, true), [null, "cancelled", "done"]);
});

test("adopts legacy fixed rows and adds absent kinds once", (t) => {
  verify(
    fixture(t, false, true),
    [null, "cancelled", "done", "in_progress", "in_review", "ready", "todo"],
    process.env.LVK_GRAPH_STATUS_MIGRATION,
  );
});

test("legacy target preserves legacy columns and refuses a lossy migrated copy", (t) => {
  const legacy = fixture(t, false, false);
  assert.equal(
    seedGraphFixture(legacy.source, legacy.target, projectId).total,
    1,
  );
  const migrated = fixture(t, true, false);
  assert.throws(
    () => seedGraphFixture(migrated.source, migrated.target, projectId),
    /preserve status kinds/,
  );
});

test("fixture preserves the system label and counts only eligible graph endpoints", (t) => {
  const { source, target } = fixture(t, true, true);
  const input = new DatabaseSync(source);
  const system = Buffer.alloc(16, 6);
  const tag = Buffer.alloc(16, 7);
  input
    .prepare(
      "INSERT INTO local_issues (id,project_id,status_id,archived) VALUES (?,?,?,1)",
    )
    .run(system, project, done);
  input
    .prepare("INSERT INTO local_tags VALUES (?,?,?,?)")
    .run(tag, project, " SyStEm ", "#888");
  input
    .prepare("INSERT INTO local_issue_tags VALUES (?,?,?)")
    .run(Buffer.alloc(16, 8), system, tag);
  input
    .prepare(
      "INSERT INTO local_issue_relationships (id, issue_id, related_issue_id, relationship_type) VALUES (?, ?, ?, 'related')",
    )
    .run(Buffer.alloc(16, 9), system, Buffer.alloc(16, 5));
  input.close();
  const result = seedGraphFixture(source, target, projectId);
  assert.equal(result.total, 2);
  assert.equal(result.eligible, 1);
  assert.equal(result.recorded, 1);
  assert.equal(result.eligibleRelationships, 0);
});
