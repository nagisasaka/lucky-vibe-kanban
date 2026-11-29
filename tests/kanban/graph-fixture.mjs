import assert from "node:assert/strict";
import { realpathSync } from "node:fs";
import { basename, dirname } from "node:path";
import { DatabaseSync } from "node:sqlite";

export function seedGraphFixture(sourcePath, targetPath, projectId) {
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
    copy(
      "local_project_statuses",
      "id,project_id,name,color,sort_order,hidden,created_at",
      "project_id=?",
      project,
    );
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
    return { total, recorded, registered, chunks };
  } finally {
    output.close();
    input.close();
  }
}
