// Run only inside the disposable phase3 fixture. Use Git hooks to hold a
// checkout in progress and actual Worker ref locks to interrupt deletion.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { readFile, readdir, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { verifyCreate, disconnectDuringRestore } from "./workspace-browser.mjs";
import { makeLinkedIssue } from "./remote-mcp.mjs";

export async function verifyLifecycle({
  a,
  b,
  api,
  base,
  post,
  main,
  repos,
  until,
  git,
  db,
  asId,
  idBuf,
  hold,
}) {
  const [repo] = repos;
  const url = (id) => "/workspaces/" + id;
  const location = (id) => api(url(id) + "/execution-host");
  const rows = (table, id) =>
    db
      .prepare("SELECT * FROM " + table + " WHERE workspace_id=?")
      .all(idBuf(id));
  const store = async (id) =>
    join(
      main,
      "runtime/workspace-snapshots",
      id,
      String((await location(id)).generation),
    );
  const root = async (worker, id) =>
    join(
      worker.home,
      "runtime/worker/workspaces",
      id + "-" + (await location(id)).generation,
    );
  const discard = async (id, branches) => {
    await api(url(id) + "?delete_branches=" + branches, "DELETE");
    for (const table of ["workspace_assignments", "workspace_collections"])
      assert.equal(rows(table, id).length, 0);
  };
  // Close Chromium while Main awaits the initial upload. A second case
  // also loses the Worker, which must take the ordinary failure path.
  for (const fail of [true, false]) {
    const duringPlacement = hold();
    await verifyCreate({ base, api, repo, worker: b.id, duringPlacement });
    const release = await duringPlacement;
    const id = asId(
      db
        .prepare(
          "SELECT workspace_id FROM workspace_assignments WHERE pending IS NOT NULL",
        )
        .get().workspace_id,
    );
    if (fail) await b.stop();
    release();
    if (fail) {
      await until(
        "failed placement",
        async () => (await location(id)).sync_status === "placement_failed",
      );
      await b.run();
      assert.equal(rows("agent_runs", id).length, 0);
      await discard(id, true);
      continue;
    }
    await until("launch after browser close", () =>
      rows("agent_runs", id).some((r) => r.status === "awaiting_approval"),
    );
    const [run] = rows("agent_runs", id);
    assert.equal(rows("agent_runs", id).length, 1);
    assert.equal(
      db
        .prepare(
          "SELECT COUNT(*) AS n FROM execution_processes WHERE run_reason='setupscript' AND session_id=?",
        )
        .get(run.session_id).n,
      1,
    );
    const runUrl = "/agent-runs/" + asId(run.id);
    await post(runUrl + "/cancel", {
      command_id: randomUUID(),
      correlation_id: randomUUID(),
      idempotency_key: randomUUID(),
      created_at: new Date().toISOString(),
      reason: "cleanup",
    });
    await until(
      "cancel before archive",
      async () => (await api(runUrl)).status === "cancelled",
    );
    const storage = await store(id);
    await post(
      url(id) + "/archive/confirm",
      await post(url(id) + "/archive/prepare"),
    );
    assert.ok(!existsSync(storage));
    const hook = join(repo.path, ".git/hooks/post-checkout");
    const marker = join(main, "checkout");
    const sessions = rows("sessions", id).length;
    for (const code of [1, 0]) {
      await writeFile(
        hook,
        `#!/bin/sh\necho started >> "$LVK_INSTANCE_DIR/checkout"\nwhile test ! -e "$LVK_INSTANCE_DIR/resume"; do sleep .05; done\nexit ${code}\n`,
        { mode: 0o700 },
      );
      await disconnectDuringRestore(base, id, () => existsSync(marker));
      await writeFile(join(main, "resume"), "");
      if (code) {
        await until(
          "failed checkout cleaned",
          async () =>
            (await readdir(join(main, "runtime/worktrees"))).length === 0,
        );
        assert.ok((await api(url(id))).archived);
        assert.equal(rows("sessions", id).length, sessions);
      } else {
        await until(
          "local restore",
          async () => (await location(id)).execution_host_id === "main",
        );
        assert.equal(rows("sessions", id).length, sessions + 1);
        assert.equal((await readFile(marker, "utf8")).trim(), "started");
        assert.ok(
          existsSync(
            join((await api(url(id))).container_ref, "alpha/tracked.txt"),
          ),
        );
      }
      await rm(hook);
      await rm(marker);
      await rm(join(main, "resume"));
    }
    await discard(id, true);
    console.log(
      "PASS Chromium disconnected during placement and unarchive, success and failure, single Setup, Run and restore",
    );
  }

  const linked_issue = await makeLinkedIssue({ base, api, repos });
  const project_id = linked_issue.remote_project_id;
  const board = "/board/issues/" + linked_issue.issue_id;
  const prepare = (action) =>
    post(board + "/" + action + "/prepare", {
      project_id,
      archive_workspaces: true,
    });
  const confirm = (action, { confirmation_token }) =>
    post(board + "/" + action + "/confirm", {
      project_id,
      confirmation_token,
      request_id: randomUUID(),
    });
  const launch = async (worker) => {
    const { workspace, agent_run } = await post("/workspaces/start", {
      linked_issue,
      execution_host_id: worker.id,
      name: "lifecycle",
      repos: [{ repo_id: repo.id, target_branch: "main" }],
      executor_config: {
        executor: "CODEX",
        execution_mode: "code",
        permission_policy: "SUPERVISED",
      },
      prompt: "User feedback: finish",
    });
    await until(
      "collected",
      async () =>
        (await api("/agent-runs/" + agent_run.agent_run_id)).status ===
        "succeeded",
    );
    assert.equal(rows("workspace_collections", workspace.id).length, 1);
    return workspace;
  };
  const first = await launch(a),
    second = await launch(b);
  const x = first.id,
    y = second.id;
  const old = await root(a, x),
    other = await root(b, y);
  const sx = await store(x),
    sy = await store(y);
  const collision = async () => {
    await assert.rejects(discard(x, false), /409.*[Aa]rchive/);
    const preview = await prepare("delete");
    assert.equal(
      preview.workspaces.find((w) => w.workspace_id === x).reason,
      "archive_required",
    );
    assert.equal((await confirm("delete", preview)).status, "failed");
  };
  await collision();
  for (const online of [false, true, false]) {
    const one = await post(url(x) + "/archive/prepare");
    const all = await prepare("archive");
    if (online) await a.run();
    else await a.stop();
    await assert.rejects(post(url(x) + "/archive/confirm", one), /409/);
    assert.equal((await confirm("archive", all)).status, "failed");
    for (const id of [x, y]) {
      const [assignment] = rows("workspace_assignments", id);
      assert.equal(assignment.revoked, 0);
      assert.equal(assignment.pending, null);
    }
  }
  await collision();
  // Fail physical cleanup after A has been revoked. Neither publication
  // can be removed before the archive transaction actually commits.
  const branch = git(join(other, "files/alpha"), "branch", "--show-current");
  const lock = join(
    b.home,
    "runtime/worker/repositories",
    repo.id + ".git/refs/heads/" + branch + ".lock",
  );
  await writeFile(lock, "busy");
  const group = await confirm("archive", await prepare("archive"));
  assert.notEqual(group.status, "succeeded");
  assert.equal((await location(x)).sync_status, "revoked");
  assert.equal((await location(y)).sync_status, "archiving");
  assert.ok(existsSync(sx) && existsSync(sy));
  const request = rows("workspace_assignments", y)[0].pending;
  await rm(lock);
  await b.stop();
  await b.run();
  assert.equal(rows("workspace_assignments", y)[0].pending, request);
  const follow = (id) =>
    post("/sessions/" + asId(rows("sessions", id)[0].id) + "/follow-up", {
      executor_config: { executor: "CODEX", execution_mode: "code" },
      prompt: "User feedback: finish",
    });
  await assert.rejects(follow(y));
  await post(
    url(y) + "/archive/confirm",
    await post(url(y) + "/archive/prepare"),
  );
  assert.ok(!existsSync(sy) && !existsSync(other));
  assert.ok(existsSync(sx) && existsSync(old));
  console.log(
    "PASS risk changes both ways, active assignment deletion refused, mixed Issue archive preserves snapshots, partial cleanup retry",
  );
  const relocate = async (id, host) =>
    post(url(id) + "/execution-host", {
      action: "relocate",
      generation: (await location(id)).generation,
      execution_host_id: host,
      confirm_loss: true,
    });
  await a.run();
  const third = await launch(a);
  const left = await root(a, third.id);
  await a.stop();
  const block = join(b.home + "-home", "hold-setup");
  await writeFile(block, "");
  await assert.rejects(relocate(third.id, b.id), /script failed/);
  await rm(block);
  assert.equal((await location(third.id)).sync_status, "revoked");
  assert.equal((await api(url(third.id))).container_ref, null);
  await discard(third.id, false);
  assert.ok(git(repo.path, "rev-parse", third.branch));
  assert.ok(existsSync(left));
  console.log(
    "PASS permanent deletion after failed offline relocation preserves Worker and selected Main branch",
  );

  await relocate(x, b.id);
  assert.ok(existsSync(old) && !existsSync(sx));
  await b.stop();
  await post(
    url(x) + "/archive/confirm",
    await post(url(x) + "/archive/prepare"),
  );
  assert.ok(!existsSync(await store(x)));
  await discard(x, true);
  await until(
    "branch deleted",
    () => !git(repo.path, "branch", "--list", first.branch),
  );
  const deleted = await confirm("delete", await prepare("delete"));
  assert.equal(deleted.status, "succeeded", deleted.result);
  for (const table of ["workspace_assignments", "workspace_collections"])
    assert.equal(rows(table, y).length, 0);
  assert.ok(git(repo.path, "rev-parse", second.branch));
  assert.ok(existsSync(old));
  console.log(
    "PASS move from preserved publication, offline archive, Workspace and Issue permanent deletion with branch choices",
  );
}
