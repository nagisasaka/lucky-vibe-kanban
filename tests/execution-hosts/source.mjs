// Run with phase3.mjs --source. All Git, SQLite and MCP operations are scoped
// to the disposable Main and Worker of this test.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { chmod, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { chromium, expect } from "@playwright/test";
import { makeLinkedIssue, nativeClient } from "./remote-mcp.mjs";

export async function verifySource({
  main,
  base,
  api,
  post,
  repos,
  a,
  until,
  git,
  identity,
  idBuf,
  asId,
}) {
  const rpc = await nativeClient(main, base);
  const linked_issue = await makeLinkedIssue({ base, api, repos });
  const executor_config = {
    executor: "CODEX",
    execution_mode: "code",
    permission_policy: "SUPERVISED",
  };
  const db = new DatabaseSync(join(main, "data/db.v2.sqlite"));
  const browser = await chromium.launch({ headless: true });
  try {
    for (const worker of [null, a]) {
      const { workspace, agent_run } = await post("/workspaces/start", {
        linked_issue,
        execution_host_id: worker?.id ?? "main",
        name: worker ? "remote" : "local",
        repos: [{ repo_id: repos[0].id, target_branch: "main" }],
        executor_config,
        prompt: "FIXTURE_COMMAND",
      });
      const ws = workspace.id;
      const host = "/workspaces/" + ws + "/execution-host";
      const { generation } = await api(host);
      const dir = worker
        ? join(
            worker.home,
            "runtime/worker/workspaces",
            ws + "-" + generation,
            "files",
          )
        : workspace.container_ref;
      const repo = join(dir, "alpha");
      const sid = asId(
        db
          .prepare("SELECT id FROM sessions WHERE workspace_id=?")
          .get(idBuf(ws)).id,
      );
      const session = "/sessions/" + sid;
      const read = (agent_run_id) => rpc("get_run", { run_id: agent_run_id });
      const approval = (r) =>
        until("approval", async () =>
          (await api("/agent-runs/" + r + "/events")).events.find(
            (e) => e.payload.type === "approval_requested",
          ),
        );
      const approve = async (r, gate) => {
        await post("/agent-runs/" + r + "/approval", {
          ...identity(),
          approval_id: gate.payload.data.approval_id,
          event_id: gate.event_id,
          approved: true,
        });
        await until(
          "success",
          async () => (await api("/agent-runs/" + r)).status === "succeeded",
        );
      };
      const manifests = (r) =>
        db
          .prepare("SELECT * FROM repository_change_manifests WHERE id=?")
          .all(idBuf(r));
      const receipt = (gate) =>
        db
          .prepare("SELECT heads FROM workspace_collections WHERE request_id=?")
          .get(idBuf(gate.run_attempt_id));
      const first = agent_run.agent_run_id;
      const gate = await approval(first);
      if (!worker) {
        const origin = join(main, "test-origin.git");
        git(repo, "clone", "-q", "--bare", repos[0].path, origin);
        git(repo, "remote", "add", "origin", origin);
      }
      const page = await browser.newPage({ locale: "en-US" });
      await page.route(
        (url) => url.origin !== base,
        (route) => route.abort(),
      );
      await page.goto(base + "/workspaces/" + ws + "?session_id=" + sid);
      const check = async (r, warning, commit) => {
        const detail = await until("saved warning", async () => {
          const list = await rpc("list_run_events", {
            run_id: r,
          });
          return list.items.find(
            (e) =>
              e.event.type === "system_message" &&
              e.event.content?.includes(warning),
          );
        });
        assert.match(detail.event.content, /Repository: alpha/);
        if (commit) assert.match(detail.event.content, /未コミット/);
        const status = await read(r);
        assert.equal(status.status, "succeeded");
        assert.equal(
          status.auto_commit_warning?.event_id,
          commit ? detail.event_id : undefined,
        );
        assert.equal(manifests(r).length, 0);
        await expect(
          page.getByText(warning, { exact: false }).last(),
        ).toBeVisible({ timeout: 20000 });
        await page.reload();
        await expect(
          page.getByText(warning, { exact: false }).last(),
        ).toBeVisible({ timeout: 20000 });
      };
      const follow = async () =>
        (
          await post(session + "/follow-up", {
            executor_config,
            prompt: "FIXTURE_COMMAND",
          })
        ).agent_run_id;
      const hooks = join(dir, ".lvk/local/hooks");
      await mkdir(hooks, { recursive: true });
      git(repo, "add", "-A");
      git(repo, "commit", "-qm", "Agent commit");
      const head = git(repo, "rev-parse", "HEAD");
      git(repo, "config", "core.hooksPath", hooks);
      const hook = join(hooks, "pre-commit"),
        log = join(hooks, "calls");
      await writeFile(
        hook,
        '#!/bin/sh\necho x >> "$(dirname "$0")/calls"\nexit 1\n',
      );
      await chmod(hook, 0o755);
      await writeFile(join(repo, "source"), "fix me");
      if (!worker)
        await post(session + "/queue", {
          message: "FIXTURE_COMMAND",
          executor_config,
        });
      await approve(first, gate);
      await check(first, "自動コミットに失敗しました", true);
      assert.equal(git(repo, "rev-parse", "HEAD"), head);
      assert.equal(await readFile(join(repo, "source"), "utf8"), "fix me");
      if (worker) {
        assert.equal(JSON.parse(receipt(gate).heads)[repos[0].id], head);
        assert.equal((await read(first)).remote_result.collection_error, null);
      } else {
        assert.equal((await api(session + "/queue")).paused, true);
        await api(session + "/queue", "DELETE");
        for (const route of ["git/push", "git/push/force", "pull-requests"]) {
          await assert.rejects(
            post("/workspaces/" + ws + "/" + route, {
              repo_id: repos[0].id,
              title: "isolated",
            }),
            /uncommitted changes/,
          );
        }
      }
      const admitted = await rpc("continue_session", {
        session_id: sid,
        expected_run_id: first,
        request_id: randomUUID(),
        prompt: "FIXTURE_COMMAND",
      });
      assert.equal(admitted.status, "succeeded", JSON.stringify(admitted));
      const second = admitted.result.run_id;
      const next = await approval(second);
      assert.equal(await readFile(log, "utf8"), "x\n");
      await rm(hook);
      git(repo, "config", "--unset", "core.hooksPath");
      await writeFile(join(repo, "source"), "fixed");
      db.exec(
        "CREATE TRIGGER reject_manifest BEFORE INSERT ON repository_change_manifests BEGIN SELECT RAISE(ABORT,'fixture'); END",
      );
      try {
        await approve(second, next);
        await check(second, "Change Manifest が作成できませんでした", false);
      } finally {
        db.exec("DROP TRIGGER reject_manifest");
      }
      assert.equal(git(repo, "show", "HEAD:source"), "fixed");
      if (worker)
        assert.equal(
          JSON.parse(receipt(next).heads)[repos[0].id],
          git(repo, "rev-parse", "HEAD"),
        );
      // Remove only the Manifest base after launch. Official branch HEAD stays readable.
      const missing = await follow();
      const missingGate = await approval(missing);
      const ref = worker
        ? "refs/lvk/base/" + ws + "-" + generation
        : "refs/heads/main";
      const original = git(repo, "rev-parse", ref);
      await writeFile(join(repo, "source"), "new edit");
      git(repo, "update-ref", "-d", ref);
      try {
        await approve(missing, missingGate);
        await check(missing, "分岐点の取得に失敗しました", false);
        assert.equal(git(repo, "show", "HEAD:source"), "new edit");
        if (worker)
          assert.equal(
            JSON.parse(receipt(missingGate).heads)[repos[0].id],
            git(repo, "rev-parse", "HEAD"),
          );
      } finally {
        git(repo, "update-ref", ref, original);
      }
      const third = await follow();
      const last = await approval(third);
      assert.equal(manifests(second).length, 0);
      await writeFile(join(repo, "source"), "third");
      if (worker) {
        // Leave a real partial collection. Remove the saved reply to simulate
        // interruption between the Git write and result publication.
        const lock = join(
          repos[0].path,
          ".git/refs/heads/" + workspace.branch + ".lock",
        );
        await writeFile(lock, "busy");
        await approve(third, last);
        assert.ok((await read(third)).remote_result.collection_error);
        await rm(lock);
        const sha = git(repo, "rev-parse", "HEAD");
        await rm(join(dir, "../result-" + last.run_attempt_id));
        await writeFile(join(repo, "source"), "still pending");
        const prepared = join(dir, "../coding.json");
        const original = await readFile(prepared, "utf8");
        const wrong = JSON.parse(original);
        assert.deepEqual(wrong.runs, []);
        wrong.target.attempt_id = randomUUID();
        await writeFile(prepared, JSON.stringify(wrong));
        const collect = () =>
          post(host, {
            action: "collect",
            generation,
            attempt_id: last.run_attempt_id,
          });
        await assert.rejects(collect(), /Wrong coding Attempt/);
        assert.equal(receipt(last), undefined);
        await writeFile(prepared, original);
        await collect();
        await check(third, "自動コミットの結果を確認できませんでした", true);
        assert.equal(JSON.parse(receipt(last).heads)[repos[0].id], sha);
        assert.equal(git(repo, "rev-parse", "HEAD"), sha);
        const fourth = await follow();
        await approve(fourth, await approval(fourth));
        assert.equal(git(repo, "show", "HEAD:source"), "still pending");
        assert.equal(manifests(third).length, 0);
      } else {
        await post(session + "/queue", {
          message: "User feedback: finish",
          executor_config,
        });
        await approve(third, last);
        await until(
          "queued run",
          async () =>
            db
              .prepare(
                "SELECT count(*) AS n FROM agent_runs WHERE session_id=?",
              )
              .get(idBuf(sid)).n === 5,
        );
        assert.equal(manifests(third).length, 1);
      }
      await page.close();
      console.log(
        "PASS",
        worker ? "Worker" : "Main",
        "hook refusal, correction, Manifest failure, UI reload and MCP",
      );
    }
  } finally {
    await browser.close();
    db.close();
  }
}
