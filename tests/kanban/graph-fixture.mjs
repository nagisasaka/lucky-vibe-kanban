import assert from "node:assert/strict";
import { readFileSync, realpathSync } from "node:fs";
import { basename, dirname } from "node:path";
import { DatabaseSync } from "node:sqlite";

const fixedStatusMigration = new URL(
  "../../crates/db/migrations/20261129000000_fixed_project_statuses.sql",
  import.meta.url,
);

function hasStatusKind(db) {
  return db
    .prepare("PRAGMA table_info(local_project_statuses)")
    .all()
    .some(({ name }) => name === "kind");
}

function adoptLegacyStatuses(output, migrationPath) {
  const migration = readFileSync(migrationPath, "utf8");
  // The fixture target already has the schema. Use the production migration's
  // status data changes on the copied rows, excluding its Run migration.
  const view = "CREATE VIEW confirmed_legacy_project_statuses";
  const viewStart = migration.indexOf(view);
  const start =
    viewStart >= 0 ? viewStart : migration.indexOf("WITH adoption(");
  const end = migration.indexOf("ALTER TABLE agent_runs ADD COLUMN");
  assert.ok(start >= 0 && end > start, "Fixed-status migration changed");
  output.exec(
    migration
      .slice(start, end)
      .replace(
        view,
        "CREATE VIEW IF NOT EXISTS confirmed_legacy_project_statuses",
      ),
  );
}

export function seedGraphFixture(
  sourcePath,
  targetPath,
  projectId,
  migrationPath = fixedStatusMigration,
) {
  const source = realpathSync(sourcePath);
  const target = realpathSync(targetPath);
  assert.notEqual(source, target);
  assert.match(basename(dirname(dirname(target))), /^kanban-graph-fixture-/);
  const project = Buffer.from(projectId.replaceAll("-", ""), "hex");
  const input = new DatabaseSync(source, { readOnly: true });
  const output = new DatabaseSync(target);
  try {
    input.exec("BEGIN");
    output.exec("PRAGMA foreign_keys=ON; BEGIN; PRAGMA defer_foreign_keys=ON");
    assert.equal(
      output.prepare("SELECT count(*) AS n FROM projects").get().n,
      0,
    );

    function copy(table, columns, condition, ...parameters) {
      const rows = input
        .prepare(`SELECT ${columns} FROM ${table} WHERE ${condition}`)
        .all(...parameters);
      const names = columns.split(",");
      const insert = output.prepare(
        `INSERT INTO ${table} (${columns}) VALUES (${names.map(() => "?").join(",")})`,
      );
      for (const row of rows) insert.run(...names.map((name) => row[name]));
      return rows.length;
    }

    assert.equal(
      copy("projects", "id,name,key,issue_number_high_water", "id=?", project),
      1,
    );
    const sourceHasKind = hasStatusKind(input);
    const targetHasKind = hasStatusKind(output);
    assert.ok(
      !sourceHasKind || targetHasKind,
      "A migrated graph source requires a target that can preserve status kinds",
    );
    copy(
      "local_project_statuses",
      "id,project_id,name,color,sort_order,hidden,created_at" +
        (sourceHasKind ? ",kind" : ""),
      "project_id=?",
      project,
    );
    if (targetHasKind && !sourceHasKind)
      adoptLegacyStatuses(output, migrationPath);
    const total = copy(
      "local_issues",
      "id,project_id,issue_number,simple_id,status_id,title,description," +
        "priority,sort_order,parent_issue_id,parent_issue_sort_order," +
        "created_at,updated_at,archived",
      "project_id=?",
      project,
    );
    const membership = "SELECT id FROM local_issues WHERE project_id=?";
    const recorded = copy(
      "local_issue_relationships",
      "id,issue_id,related_issue_id,relationship_type,created_at",
      `issue_id IN (${membership}) AND related_issue_id IN (${membership})`,
      project,
      project,
    );
    copy("local_tags", "id,project_id,name,color", "project_id=?", project);
    copy(
      "local_issue_tags",
      "id,issue_id,tag_id",
      `issue_id IN (${membership}) AND tag_id IN (SELECT id FROM local_tags WHERE project_id=?)`,
      project,
      project,
    );
    const eligibleRows = `SELECT id FROM local_issues i WHERE project_id=? AND NOT EXISTS (
      SELECT 1 FROM local_issue_tags link JOIN local_tags tag ON tag.id=link.tag_id
      WHERE link.issue_id=i.id AND tag.project_id=i.project_id AND lower(trim(tag.name))='system'
    )`;
    const eligible = output
      .prepare(`SELECT count(*) AS n FROM (${eligibleRows})`)
      .get(project).n;
    const eligibleRelationships = output
      .prepare(
        `SELECT count(*) AS n FROM local_issue_relationships
       WHERE issue_id IN (${eligibleRows}) AND related_issue_id IN (${eligibleRows})`,
      )
      .get(project, project).n;
    const registered = copy(
      "issue_embedding_index",
      "issue_id,content_hash,model_fingerprint",
      `issue_id IN (${membership})`,
      project,
    );
    const chunks = copy(
      "issue_embedding_chunks",
      "issue_id,chunk_index,embedding",
      `issue_id IN (${membership})`,
      project,
    );
    assert.equal(output.prepare("PRAGMA foreign_key_check").get(), undefined);
    output.exec("COMMIT");
    return {
      total,
      recorded,
      registered,
      chunks,
      eligible,
      eligibleRelationships,
    };
  } finally {
    output.close();
    input.close();
  }
}
