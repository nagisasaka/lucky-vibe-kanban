// Isolated phase3.mjs fixture. Use the authenticated native entry for the
// shared MCP tools. OAuth/JWT admission is covered by the server tests.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFile, rename, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

export async function nativeClient(main, base) {
  const token = (
    await readFile(join(main, "data/access-internal.token"), "utf8")
  ).trim();

  return async (name, args) => {
    const response = await fetch(base + "/api/mcp/native", {
      method: "POST",
      headers: {
        "x-lvk-internal-token": token,
        "Content-Type": "application/json",
        Accept: "application/json, text/event-stream",
      },
      body: JSON.stringify({
        jsonrpc: "2.0",
        method: "tools/call",
        id: 1,
        params: { name, arguments: args },
      }),
    });
    assert.equal(response.status, 200, name);
    const { result } = await response.json();
    assert.equal(
      result?.isError,
      result?.structuredContent?.status === "failed",
      JSON.stringify(result)?.slice(0, 1024),
    );
    return result.structuredContent;
  };
}

export async function verifyRemoteMcp({
  main,
  base,
  api,
  repos,
  a,
  b,
  cleanupWarning,
}) {
  const rpc = await nativeClient(main, base);
  const wait = async (probe, description) => {
    const deadline = Date.now() + 60000;
    while (Date.now() < deadline) {
      const result = await probe();
      if (result) return result;
      await sleep(200);
    }
    throw new Error("Timeout waiting for " + description);
  };
  const mutate = async (name, args) => {
    const request_id = randomUUID();
    let result = await rpc(name, { request_id, ...args });
    return wait(async () => {
      if (["running", "accepted"].includes(result.status)) {
        result = await rpc("get_operation", { request_id });
        return false;
      }
      return result;
    }, name);
  };
  const { csrf } = await (await fetch(base + "/api/access/status")).json();
  const response = await fetch(base + "/api/local/v1/projects", {
    method: "POST",
    headers: {
      Origin: base,
      "x-lvk-csrf": csrf,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      name: "Isolated MCP placement",
      key: "MCP",
      color: "210 80% 52%",
    }),
  });
  assert.equal(response.status, 200);
  const { data: project } = await response.json();
  await api("/scratch/PROJECT_REPO_DEFAULTS/" + project.id, "PUT", {
    payload: {
      type: "PROJECT_REPO_DEFAULTS",
      data: {
        repos: repos.map((r) => ({ repo_id: r.id, target_branch: "main" })),
        directory_path: null,
      },
    },
  });
  const board = await boardClient(base);
  const { project_statuses } = await board(
    "/fallback/project_statuses?project_id=" + project.id,
  );
  const issue = await board("/issues", {
    project_id: project.id,
    status_id: project_statuses.find((s) => s.name === "Ready").id,
    title: "Archive test",
    description: "fixture",
    sort_order: 0,
    extension_metadata: {},
  });
  const start = await mutate("start_workspace", {
    name: "MCP placement",
    prompt: "User feedback: finish",
    engine: "CODEX",
    execution_host_id: a.id,
    repositories: repos.map((r) => ({
      repository_id: r.id,
      target_branch: "main",
    })),
  });
  assert.equal(start.status, "succeeded", JSON.stringify(start));
  const { workspace_id, run_id } = start.result;
  const inspect = () => rpc("get_workspace", { workspace_id });
  await wait(
    async () => (await api("/agent-runs/" + run_id)).status === "succeeded",
    "MCP Run collection",
  );
  const before = await inspect();
  assert.equal(before.workspace_root, null);
  assert.equal(before.execution_host_id, a.id);
  assert.equal(before.connected, true);
  assert.ok(before.last_synced_at);
  await a.stop();
  assert.equal((await inspect()).connected, false);
  const offline = await mutate("start_session", {
    workspace_id,
    prompt: "User feedback: unavailable",
  });
  assert.equal(offline.status, "failed", JSON.stringify(offline));
  assert.equal((await inspect()).session_count, before.session_count);
  await a.run();
  for (const execution_host_id of [b.id, "main", a.id]) {
    const { generation } = await inspect();
    const result = await mutate("relocate_workspace", {
      workspace_id,
      execution_host_id,
      generation,
    });
    assert.equal(result.status, "succeeded", JSON.stringify(result));
    const current = await inspect();
    assert.equal(current.execution_host_id, execution_host_id);
    assert.equal(current.workspace_root === null, execution_host_id !== "main");
    assert.equal(current.branch, before.branch);
    assert.notEqual(current.generation, generation);
  }
  const stale = await mutate("relocate_workspace", {
    workspace_id,
    execution_host_id: b.id,
    generation: before.generation,
  });
  assert.equal(stale.status, "failed", JSON.stringify(stale));
  assert.equal((await inspect()).execution_host_id, a.id);
  const next = await mutate("start_session", {
    workspace_id,
    engine: "CODEX",
    prompt: "User feedback: after move",
  });
  assert.equal(next.status, "succeeded", JSON.stringify(next));
  await wait(
    async () =>
      (await api("/agent-runs/" + next.result.run_id)).status === "succeeded",
    "MCP after move",
  );
  assert.notEqual(next.result.session_id, start.result.session_id);
  const link = { project_id: project.id, issue_id: issue.id };
  const linked = await mutate("update_workspace", { ...link, workspace_id });
  assert.equal(linked.status, "succeeded", JSON.stringify(linked));
  for (const offline of [false, true]) {
    for (const group of [false, true]) {
      const worker = group ? b : a;
      if ((await inspect()).execution_host_id === "main") {
        const moved = await mutate("relocate_workspace", {
          workspace_id,
          generation: (await inspect()).generation,
          execution_host_id: worker.id,
        });
        assert.equal(moved.status, "succeeded", JSON.stringify(moved));
      }
      // Fail Main cleanup for connected archives. The only client warning
      // should still be the retained Worker in the disconnected cases.
      const store = join(
        main,
        "runtime/workspace-snapshots",
        workspace_id,
        String((await inspect()).generation),
      );
      if (offline) await worker.stop();
      else {
        await rename(store, store + ".saved");
        await writeFile(store, "blocked");
      }
      const archived = group
        ? await mutate("archive_issue", { ...link, archive_workspaces: true })
        : await mutate("archive_workspace", { workspace_id });
      assert.equal(archived.status, "succeeded", JSON.stringify(archived));
      const result = group
        ? archived.result.workspaces.find(
            (w) => w.workspace_id === workspace_id,
          )
        : archived.result;
      assert.equal(result.workspace_id, workspace_id);
      assert.equal(Boolean(result.warning), offline);
      if (!offline) await cleanupWarning(store);
      if (group) {
        const reopened = await mutate("unarchive_issue", link);
        assert.equal(reopened.status, "succeeded", JSON.stringify(reopened));
        assert.equal((await api("/workspaces/" + workspace_id)).archived, true);
      }
      if (group && offline) {
        await worker.run();
        continue;
      }
      if (!offline) await worker.stop();
      const restored = await mutate("unarchive_workspace", { workspace_id });
      assert.equal(restored.status, "succeeded", JSON.stringify(restored));
      assert.equal((await inspect()).execution_host_id, "main");
      assert.equal((await inspect()).branch, before.branch);
      await worker.run();
      assert.equal((await inspect()).execution_host_id, "main");
    }
  }
  console.log(
    "PASS one-call online and offline MCP Workspace and Issue archive, warnings, unarchive on Main",
  );
  console.log(
    "PASS authenticated native MCP start_workspace, get_workspace, offline refusal, all three relocation directions, stale generation and fresh Session",
  );
}

// Validate the real APH binding and process-local token. Keep the proxy event
// loop live while the stdio child waits for Main over authenticated WSS.
export async function verifyWorkerBridge({
  worker,
  workspace,
  ws,
  run,
  main,
  base,
  dropResponse,
}) {
  const { spawn } = await import("node:child_process");
  const { readdir } = await import("node:fs/promises");
  const { createInterface } = await import("node:readline");
  const { resolve } = await import("node:path");
  const privateDir = join(worker.home, "data/worker");
  let attempt;
  for (const file of await readdir(privateDir)) {
    if (!file.startsWith("agent-") || !file.endsWith(".json")) continue;
    const { target } = JSON.parse(
      await readFile(join(privateDir, file), "utf8"),
    );
    if (target.workspace_id === ws && target.run_id === run)
      attempt = target.attempt_id;
  }
  assert.ok(attempt);
  for (const selected of [run, randomUUID()]) {
    const child = spawn(resolve("target/debug/lvk-mcp"), [], {
      cwd: workspace,
      env: {
        PATH: "/usr/bin:/bin",
        LVK_MCP_BACKEND_URL: "unix://localhost/",
        LVK_MCP_TOKEN_FILE: join(privateDir, "mcp-" + attempt + ".token"),
        VK_WORKSPACE_ID: ws,
        VK_AGENT_RUN_ID: selected,
        VK_RUN_ATTEMPT_ID: attempt,
      },
      timeout: 90000,
    });
    try {
      const lines = createInterface({ input: child.stdout })[
        Symbol.asyncIterator
      ]();
      const call = async (method, params, id = 1) => {
        child.stdin.write(
          JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n",
        );
        const reply = await lines.next();
        assert.equal(reply.done, false, "lvk-mcp exited before replying");
        const value = JSON.parse(reply.value);
        assert.ok(value.id === id);
        return value;
      };
      const hello = await call("initialize", {
        protocolVersion: "2025-03-26",
        capabilities: {},
        clientInfo: { name: "fixture", version: "1" },
      });
      if (selected !== run) {
        assert.ok(hello.error);
        continue;
      }
      assert.ok(hello.result?.protocolVersion, JSON.stringify(hello));
      const value = await call("tools/call", {
        name: "get_workspace",
        arguments: { workspace_id: ws },
      });
      assert.equal(
        value.result?.structuredContent?.execution_host_id,
        worker.id,
        JSON.stringify(value),
      );
      assert.equal(value.result.structuredContent.workspace_root, null);
      const tool = (name, args, id) =>
        call("tools/call", { name, arguments: args }, id);
      await verifyAttachments({ worker, workspace, main, dropResponse, tool });
      await verifyWorkspaceUpload({ base, ws, workspace });
    } finally {
      child.kill();
    }
  }
  console.log(
    "PASS Worker lvk-mcp through Unix IPC, live APH binding and WSS, mismatched Run refused",
  );
}

async function boardClient(base) {
  const { csrf } = await (await fetch(base + "/api/access/status")).json();
  const board = async (path, data) => {
    const response = await fetch(base + "/api/local/v1" + path, {
      method: data ? "POST" : "GET",
      headers: {
        Origin: base,
        "x-lvk-csrf": csrf,
        "Content-Type": "application/json",
      },
      body: JSON.stringify(data),
    });
    const body = await response.json();
    assert.ok(response.ok, JSON.stringify(body));
    return body.data ?? body;
  };
  return board;
}

let issue_id;
let other;

export async function makeLinkedIssue({ base, api, repos }) {
  const board = await boardClient(base);
  const project = await board("/projects", {
    key: "IPC",
    name: "Worker IPC",
    color: "#008855",
  });
  const { project_statuses } = await board(
    "/fallback/project_statuses?project_id=" + project.id,
  );
  const createIssue = (title) =>
    board("/issues", {
      project_id: project.id,
      status_id: project_statuses.find((s) => s.name === "Ready").id,
      title,
      description: "test",
      sort_order: 0,
      extension_metadata: {},
    });
  issue_id = (await createIssue("Linked issue")).id;
  other = await createIssue("Unlinked issue");
  await api("/scratch/PROJECT_REPO_DEFAULTS/" + project.id, "PUT", {
    payload: {
      type: "PROJECT_REPO_DEFAULTS",
      data: {
        repos: repos.map((r) => ({ repo_id: r.id, target_branch: "main" })),
        directory_path: null,
      },
    },
  });
  return { issue_id, remote_project_id: project.id };
}

async function verifyAttachments({
  worker,
  workspace,
  main,
  dropResponse,
  tool,
}) {
  const { DatabaseSync } = await import("node:sqlite");
  const { writeFile, symlink, rm } = await import("node:fs/promises");
  const MiB = 1024 * 1024;
  const linked = await tool("get_issue", {}, "x".repeat(4 * MiB - 1024));
  assert.equal(linked.result?.structuredContent?.id, issue_id);
  const upload = (path, issue = issue_id, request_id = randomUUID()) =>
    tool("upload_issue_attachment", { issue_id: issue, path, request_id });
  const path = ".lvk/local/output.txt";
  const link = ".lvk/local/symlink";
  await symlink("/dev/null", join(workspace, link));
  await writeFile(join(workspace, path), "data");
  for (const invalid of ["../outside", ".lvk/attachments/file", link]) {
    assert.equal((await upload(invalid)).result?.isError, true);
  }
  assert.equal((await upload(path, other.id)).result?.isError, true);
  await rm(join(workspace, link));
  for (const size of [2 * MiB + 1, 16 * MiB - 8192, 20 * MiB, 20 * MiB + 1]) {
    await writeFile(join(workspace, path), Buffer.alloc(size, "a"));
    const { result } = await upload(path);
    if (size > 20 * MiB) {
      assert.equal(result?.isError, true);
      continue;
    }
    const saved = result?.structuredContent?.result;
    assert.equal(
      saved?.attachment?.size_bytes,
      size,
      JSON.stringify(result)?.slice(0, 1024),
    );
    if (size < 16 * MiB) {
      const read = await tool("get_issue_attachment", {
        issue_id,
        attachment_id: saved.attachment_id,
      });
      assert.equal(read.result?.content[1]?.text?.length, size);
    }
  }
  console.log(
    "PASS linked Issue only, confined paths, near 4 MiB request and 16 MiB reply, 20 MiB HTTPS upload and oversize rejection",
  );

  // Drop a reply only after the mutation has reached Main. Audit admissions
  // count replays even if request_id deduplication would hide a second call.
  const db = new DatabaseSync(join(main, "data/db.v2.sqlite"), {
    readOnly: true,
  });
  try {
    const calls = () =>
      db
        .prepare(
          "SELECT count(*) n FROM access_audit WHERE action='upload_issue_attachment'",
        )
        .get().n;
    const before = calls();
    const request_id = randomUUID();
    await writeFile(join(workspace, path), "lost reply");
    dropResponse(request_id);
    const lost = await upload(path, issue_id, request_id);
    assert.equal(lost.error?.data?.request_id, request_id);
    const started = Date.now();
    const offline = await tool("get_issue", {});
    assert.ok(offline.error && Date.now() - started < 1000);
    await worker.online(true);
    const receipt = await tool("get_operation", { request_id });
    assert.equal(
      receipt.result?.structuredContent?.status,
      "succeeded",
      JSON.stringify(receipt),
    );
    assert.equal(calls(), before + 1);
  } finally {
    db.close();
  }
  await rm(join(workspace, path));
  console.log(
    "PASS lost stdio response, immediate offline refusal, operation lookup and single admission after reconnect",
  );
}

async function verifyWorkspaceUpload({ base, ws, workspace }) {
  const { csrf } = await (await fetch(base + "/api/access/status")).json();
  const body = new FormData();
  body.append("image", new Blob(["attached from chat"]), "chat.txt");
  const response = await fetch(
    base + "/api/workspaces/" + ws + "/attachments/upload",
    {
      method: "POST",
      body,
      headers: { Origin: base, "x-lvk-csrf": csrf },
    },
  );
  const result = await response.json();
  assert.ok(response.ok && result.success, JSON.stringify(result));
  assert.equal(result.data.issue_id, issue_id);
  assert.equal(
    await readFile(join(workspace, result.data.file_path), "utf8"),
    "attached from chat",
  );
  console.log(
    "PASS Workspace attachment via multipart API, verified Worker copy",
  );
}
