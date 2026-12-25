// Linux integration test with a real server, two Workers, APH and Git. The
// existing supervised fixture replaces the provider CLI and waits for approval.
// Only loopback sockets and disposable instance directories are used.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import { randomUUID } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import {
  chmod,
  copyFile,
  readlink,
  rename,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
  readdir,
} from "node:fs/promises";
import { existsSync } from "node:fs";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createServer } from "node:tls";
import { setTimeout as sleep } from "node:timers/promises";

const root = await mkdtemp(join(tmpdir(), "lvk-phase3-"));
const main = join(root, "main"),
  addr = "127.0.0.1",
  ca = join(root, "ca"),
  key = join(root, "key");
const workerSource = resolve(
  process.env.LVK_TEST_WORKER ?? "target/debug/lvk-worker",
);
const bin = (name) => resolve("target/debug", name);
const children = [],
  sockets = new Set();
let sent = 0,
  received = 0,
  puts = 0;
let logs = "",
  proxy,
  port,
  db,
  base,
  csrf,
  dropAfterDeletion,
  dropReply,
  holdTransfer;
const asId = (buf) =>
  Buffer.from(buf)
    .toString("hex")
    .replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, "$1-$2-$3-$4-$5");
const text = (file) => readFile(file, "utf8");
const idBuf = (id) => Buffer.from(id.replaceAll("-", ""), "hex");
const identity = () => ({
  command_id: randomUUID(),
  correlation_id: randomUUID(),
  idempotency_key: randomUUID(),
  created_at: new Date().toISOString(),
});
const environment = (home) => ({
  PATH: "/usr/bin:/bin",
  HOME: home + "-home",
  LVK_INSTANCE_DIR: home,
  LVK_REQUIRE_ISOLATED_INSTANCE: "1",
  CODEX_HOME: join(home, "codex"),
  TOKIO_WORKER_THREADS: "2",
  GIT_CONFIG_NOSYSTEM: "1",
});
const git = (cwd, ...args) =>
  execFileSync("git", args, {
    cwd,
    env: environment(main),
    encoding: "utf8",
  }).trim();
async function until(label, fn, timeout = 40000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const result = await fn();
    if (result) return result;
    await sleep(180);
  }
  throw Error("Timeout: " + label);
}
function start(file, args, env) {
  const child = spawn(file, args, {
    env,
    stdio: ["ignore", "pipe", "pipe"],
  });
  for (const stream of [child.stdout, child.stderr])
    stream.on("data", (d) => {
      logs = (logs + d).slice(-30000);
    });
  children.push(child);
  return child;
}
async function stop(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child, "exit");
  const force = setTimeout(() => child.kill("SIGKILL"), 5000);
  child.kill("SIGTERM");
  await done;
  clearTimeout(force);
}
async function prepare(home) {
  await mkdir(home + "-home");
  for (const dir of ["data", "codex", "runtime/worktrees"])
    await mkdir(join(home, dir), { recursive: true });
  const profile = {
    sandbox: "danger-full-access",
    base_command_override:
      "python3 " + resolve("tests/supervised/codex_fixture.py"),
    env: { CODEX_HOME: join(home, "codex") },
  };
  await writeFile(
    join(home, "data/profiles.json"),
    JSON.stringify({ executors: { CODEX: { DEFAULT: { CODEX: profile } } } }),
  );
}
async function startMain() {
  const server = start(bin("server"), [], {
    ...environment(main),
    VIBE_KANBAN_AGENT_PROCESS_HOST: bin("agent-process-host"),
    HOST: addr,
    BACKEND_PORT: "0",
    LVK_AUTH_MODE: "local",
    LVK_ACCESS_DEPLOYMENT: "local",
    DISABLE_WORKTREE_CLEANUP: "1",
  });
  await until("Main readiness", async () => {
    assert.equal(server.exitCode, null);
    try {
      port = JSON.parse(
        await text(join(main, "ports/vibe-kanban.port")),
      ).main_port;
      base = "http://" + addr + ":" + port;
      csrf = (await (await fetch(base + "/api/access/status")).json()).csrf;
      return (await fetch(base + "/api/health")).ok;
    } catch {
      return false;
    }
  });
  return server;
}
async function api(path, method = "GET", body) {
  const response = await fetch(base + "/api" + path, {
    method,
    headers: {
      "x-lvk-csrf": csrf,
      Origin: base,
      "Content-Type": "application/json",
    },
    body: body && JSON.stringify(body),
  });
  const raw = await response.text();
  if (!response.ok || !JSON.parse(raw).success)
    throw Error(path + " " + response.status + " " + raw.slice(0, 500));
  return JSON.parse(raw).data;
}
const post = (path, body = {}) => api(path, "POST", body);
async function register(name) {
  const home = join(root, name);
  const install = join(root, name + " standalone");
  await mkdir(install);
  const executable = join(install, "lvk-worker");
  await copyFile(workerSource, executable);
  await prepare(home);
  await writeFile(
    join(environment(home).HOME, ".gitconfig"),
    "[user]\nname = Worker\nemail = worker@example.invalid\n",
  );
  const { token } = await post("/execution-hosts/tokens", {
    display_name: "Worker " + name,
  });
  const registration = spawn(
    executable,
    ["register", "https://" + addr + ":" + proxy.address().port, "--ca", ca],
    { env: environment(home), stdio: "pipe", timeout: 20000 },
  );
  const done = once(registration, "close");
  registration.stdin.end(token + "\n");
  assert.equal((await done)[0], 0);
  const { host_id: id } = JSON.parse(
    await text(join(home, "data/worker/identity.json")),
  );
  let child;
  const online = async (value) =>
    until(
      "Worker " + name + " online=" + value,
      async () =>
        (await api("/execution-hosts")).hosts.find(
          (h) => h.execution_host_id === id,
        )?.online === value,
    );
  const run = async () => {
    child = start(executable, ["run"], environment(home));
    await online(true);
  };
  await run();
  return {
    id,
    home,
    executable,
    run,
    online,
    stop: async () => {
      await stop(child);
      await online(false);
    },
  };
}
const cleanupWarning = (path) =>
  until("snapshot cleanup log", () =>
    logs
      .split("\n")
      .some(
        (line) =>
          line.includes("Failed to remove Workspace snapshots") &&
          line.includes(path),
      ),
  );
function holdUpload() {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(
      () => reject(new Error("No Worker upload")),
      60000,
    ).unref();
    holdTransfer = (release) => {
      clearTimeout(timeout);
      resolve(release);
    };
  });
}

try {
  await prepare(main);
  let server = await startMain();
  const info = await api("/info");
  await api("/config", "PUT", {
    expected_revision: info.revision,
    config: {
      ...info.config,
      language: "EN",
      disclaimer_acknowledged: true,
      onboarding_acknowledged: true,
    },
  });
  execFileSync(
    "openssl",
    [
      "req",
      "-x509",
      "-newkey",
      "rsa:2048",
      "-nodes",
      "-days",
      "1",
      "-subj",
      "/CN=localhost",
      "-addext",
      "subjectAltName=IP:127.0.0.1",
      "-addext",
      "basicConstraints=critical,CA:FALSE",
      "-keyout",
      key,
      "-out",
      ca,
    ],
    { stdio: "ignore" },
  );
  proxy = createServer(
    { key: await readFile(key), cert: await readFile(ca) },
    (socket) => {
      const upstream = connect(port, addr);
      sockets.add(socket);
      socket.on("close", () => {
        sockets.delete(socket);
        upstream.destroy();
      });
      upstream.on("close", () => socket.destroy());
      upstream.on("error", () => socket.destroy());
      socket.on("error", () => upstream.destroy());
      upstream.on("data", (bytes) => {
        sent += bytes.length;
        if (dropReply && bytes.includes(dropReply)) {
          dropReply = null;
          socket.destroy();
          upstream.destroy();
        }
      });
      socket.on("data", (bytes) => {
        received += bytes.length;
        if (bytes.subarray(0, 45).toString().includes("/api/worker/transfer")) {
          puts++;
          if (holdTransfer && bytes.toString("utf8", 0, 4) === "POST") {
            upstream.pause();
            holdTransfer(() => upstream.resume());
            holdTransfer = null;
          }
        }
        if (dropAfterDeletion && !existsSync(dropAfterDeletion)) {
          dropAfterDeletion = null;
          socket.unpipe(upstream);
          upstream.destroy();
          for (const client of sockets) client.destroy();
        }
      });
      socket.pipe(upstream).pipe(socket);
    },
  );
  proxy.listen(0, addr);
  await once(proxy, "listening");
  const a = await register("A"),
    b = await register("B");
  console.log("PASS authenticated WSS to two Workers");
  const repos = [];
  for (const name of ["alpha", "beta"]) {
    const path = join(root, name);
    await mkdir(path);
    git(path, "init", "-q", "-b", "main");
    git(path, "config", "user.name", name);
    git(path, "config", "user.email", name + "@example.invalid");
    await writeFile(join(path, "tracked.txt"), "committed");
    await writeFile(join(path, ".gitignore"), "secret\n");
    git(path, "add", ".");
    git(path, "commit", "-qm", "baseline");
    await writeFile(join(path, "tracked.txt"), "not copied");
    await writeFile(join(path, "secret"), "copy me");
    const repo = await post("/repos", { path });
    await api("/repos/" + repo.id, "PUT", {
      copy_files: "secret,tracked.txt",
      setup_script:
        'test -f secret && test ! -f "$HOME/hold-setup" && echo ready > setup.txt',
      archive_script: "test -f secret && test ! -f hold-archive",
      dev_server_script:
        name === "alpha" ? "echo phase3-dev-ready; exec sleep 120" : null,
    });
    repos.push(repo);
  }
  if (process.argv.includes("--source")) {
    await (
      await import("./source.mjs")
    ).verifySource({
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
    });
  } else if (process.argv.includes("--lifecycle")) {
    db = new DatabaseSync(join(main, "data/db.v2.sqlite"), { readOnly: true });
    await (
      await import("./lifecycle.mjs")
    ).verifyLifecycle({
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
      hold: holdUpload,
      cleanupWarning,
    });
  } else if (!process.argv.includes("--no-mcp")) {
    await (
      await import("./remote-mcp.mjs")
    ).verifyRemoteMcp({ main, base, api, post, repos, a, b, cleanupWarning });
  }
  if (process.argv.includes("--load")) {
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
    const project = await board("/projects", {
      key: "PTH",
      name: "Load fixture",
      color: "#008855",
    });
    const { project_statuses } = await board(
      "/fallback/project_statuses?project_id=" + project.id,
    );
    const issue = await board("/issues", {
      project_id: project.id,
      status_id: project_statuses.find((s) => s.name === "Ready").id,
      title: "Parallel",
      description: "test",
      sort_order: 0,
      extension_metadata: {},
    });
    const config = repos.map((r) => ({ repo_id: r.id, target_branch: "main" }));
    await api("/scratch/PROJECT_REPO_DEFAULTS/" + project.id, "PUT", {
      payload: {
        type: "PROJECT_REPO_DEFAULTS",
        data: { repos: config, directory_path: null },
      },
    });
    const all = await Promise.all(
      [a, b, a, b, null].map(async (worker, index) => {
        const { workspace, agent_run } = await post("/workspaces/start", {
          execution_host_id: worker?.id ?? "main",
          name: "parallel" + index,
          repos: config,
          linked_issue: { issue_id: issue.id, remote_project_id: project.id },
          executor_config: {
            executor: "CODEX",
            execution_mode: "code",
            permission_policy: "SUPERVISED",
          },
          prompt: "FIXTURE_COMMAND",
        });
        const run = "/agent-runs/" + agent_run.agent_run_id;
        const host = "/workspaces/" + workspace.id + "/execution-host";
        const { generation } = await api(host);
        const approval = await until("approval " + index, async () =>
          (await api(run + "/events")).events.find(
            (e) => e.payload.type === "approval_requested",
          ),
        );
        const dir = worker
          ? join(
              worker.home,
              "runtime/worker/workspaces",
              workspace.id + "-" + generation,
              "files",
            )
          : workspace.container_ref;
        assert.equal(
          git(join(dir, "alpha"), "branch", "--show-current"),
          worker ? `lvk/${workspace.id}-${generation}` : workspace.branch,
        );
        return { worker, dir, workspace, run, host, generation, approval };
      }),
    );
    const remote = all.filter((w) => w.worker);
    assert.equal(new Set(all.map((w) => w.workspace.branch)).size, 5);
    const round = async (name) => {
      received = sent = puts = 0;
      const time = Date.now();
      await Promise.all(
        remote.map((w) =>
          post(w.host, { action: "sync", generation: w.generation }),
        ),
      );
      console.log(
        name,
        JSON.stringify({
          ms: Date.now() - time,
          received,
          sent,
          transfers: puts,
        }),
      );
      return puts;
    };
    await round("setup files");
    assert.equal(await round("unchanged"), 0);
    for (const w of remote)
      await writeFile(join(w.dir, "alpha/delta"), "small change");
    assert.equal(await round("small"), remote.length);
    const finish = async (w) => {
      const q = w.approval;
      await post(w.run + "/approval", {
        ...identity(),
        approval_id: q.payload.data.approval_id,
        event_id: q.event_id,
        approved: true,
      });
      await until(
        "parallel success",
        async () => (await api(w.run)).status === "succeeded",
      );
    };
    await Promise.all(all.slice(1).map(finish));
    const times = await Promise.all(
      remote.map(async (w) => (await api(w.host)).last_synced_at),
    );
    await a.stop();
    await a.run();
    await sleep(2000);
    for (const [index, w] of remote.entries())
      assert.equal((await api(w.host)).last_synced_at, times[index]);
    await writeFile(join(remote[0].dir, "alpha/timer"), "periodic");
    await until(
      "60s sync",
      async () => (await api(remote[0].host)).last_synced_at !== times[0],
      75000,
    );
    await sleep(4000);
    for (const [index, w] of remote.entries())
      if (index > 0)
        assert.equal((await api(w.host)).last_synced_at, times[index]);
    await finish(remote[0]);
    const local = all.at(-1);
    await assert.rejects(
      post(local.run + "/retry", {
        ...identity(),
        mode: "restart",
        run_attempt_id: randomUUID(),
      }),
    );
    console.log(
      "PASS shared Issue, local and four remote in parallel, active timer, idle suppression, local success Retry refusal",
    );
  } else if (
    !process.argv.includes("--source") &&
    !process.argv.includes("--mcp-only") &&
    !process.argv.includes("--lifecycle")
  ) {
    db = new DatabaseSync(join(main, "data/db.v2.sqlite"), { readOnly: true });
    const query = (sql, ...args) => db.prepare(sql).all(...args);
    const executor_config = {
      executor: "CODEX",
      execution_mode: "code",
      permission_policy: "SUPERVISED",
    };
    const linked_issue = process.argv.includes("--no-mcp")
      ? null
      : await (
          await import("./remote-mcp.mjs")
        ).makeLinkedIssue({ base, api, main, repos });
    const launch = (execution_host_id) =>
      post("/workspaces/start", {
        linked_issue,
        execution_host_id,
        name: "phase3-" + randomUUID().slice(0, 6),
        repos: repos.map((r) => ({ repo_id: r.id, target_branch: "main" })),
        executor_config,
        prompt: "FIXTURE_COMMAND",
      });
    if (
      process.argv.includes("--faults") ||
      process.argv.includes("--snapshot-fault")
    ) {
      const held = holdUpload();
      const interrupted = launch(a.id);
      const release = await Promise.race([
        held,
        interrupted.then(() => {
          throw Error("expected initial upload");
        }),
      ]);
      const failure = assert.rejects(interrupted);
      const [row] = query(
        "SELECT * FROM workspace_assignments WHERE pending IS NOT NULL",
      );
      const failedId = asId(row.workspace_id);
      const exited = once(server, "exit");
      server.kill("SIGKILL");
      await exited;
      release();
      await failure;
      server = await startMain();
      await a.online(true);
      await b.online(true);
      const failedHost = "/workspaces/" + failedId + "/execution-host";
      assert.equal((await api(failedHost)).sync_status, "placement_failed");
      await assert.rejects(
        post(failedHost, { action: "sync", generation: row.generation }),
      );
      assert.equal(
        query(
          "SELECT id FROM agent_runs WHERE workspace_id=?",
          row.workspace_id,
        ).length,
        0,
      );
      await api("/workspaces/" + failedId + "?delete_branches=true", "DELETE");
      assert.equal(
        query("SELECT * FROM workspaces WHERE id=?", row.workspace_id).length,
        0,
      );
      console.log(
        "PASS interrupted placement stays failed across restart and reconnect",
      );
    }
    async function scriptLog(processUrl, needle) {
      const socket = new WebSocket(
        base.replace("http:", "ws:") + "/api" + processUrl + "/raw-logs/ws",
      );
      let output = "";
      socket.onmessage = (e) => {
        output += e.data;
      };
      await until("script output " + needle, () => output.includes(needle));
      socket.close();
    }
    const scripts = async (
      setup_script,
      dev_server_script = "echo phase3-dev-ready; exec sleep 120",
    ) => {
      await api("/repos/" + repos[0].id, "PUT", {
        setup_script,
        dev_server_script,
        copy_files: "secret,tracked.txt",
        archive_script: "test ! -f hold-archive",
        parallel_setup_script: false,
      });
    };
    const setup =
      'test -f secret && test ! -f "$HOME/hold-setup" && echo ready > setup.txt';
    if (process.argv.includes("--faults")) {
      await scripts(
        'echo setup-before; while test ! -f "$HOME/continue"; do sleep .1; done; echo setup-after; exit 7',
      );
      const blocked = await launch(a.id);
      const id = blocked.workspace.id;
      const host = "/workspaces/" + id + "/execution-host";
      const prior = (await api(host)).last_synced_at;
      const script = await until(
        "setup started",
        () =>
          query(
            "SELECT p.* FROM execution_processes p JOIN sessions s ON p.session_id=s.id WHERE s.workspace_id=? AND p.status='running'",
            idBuf(id),
          )[0],
      );
      const logs = join(
        a.home,
        "data/worker/script-" + asId(script.id),
        "logs",
      );
      await until(
        "setup output",
        async () =>
          existsSync(logs) && (await text(logs)).includes("setup-before"),
      );
      await stop(server);
      await writeFile(join(environment(a.home).HOME, "continue"), "yes");
      server = await startMain();
      await a.online(true);
      await b.online(true);
      const processUrl = "/execution-processes/" + asId(script.id);
      await until(
        "setup failure",
        async () => (await api(processUrl)).status === "failed",
      );
      await scriptLog(processUrl, "setup-after");
      await until("reserved run failed", async () =>
        ["failed", "crashed", "cancelled"].includes(
          (await api("/agent-runs/" + blocked.agent_run.agent_run_id)).status,
        ),
      );
      assert.equal((await api(host)).last_synced_at, prior);
      assert.equal(
        query(
          "SELECT * FROM workspace_collections WHERE workspace_id=?",
          idBuf(id),
        ).length,
        0,
      );
      await post(
        "/workspaces/" + id + "/archive/confirm",
        await post("/workspaces/" + id + "/archive/prepare"),
      );
      await scripts(setup);
      console.log(
        "PASS same serial Setup across Main restart, log replay, failure without terminal sync or collection",
      );
    }
    const created = await launch(a.id);
    const ws = created.workspace.id,
      url = "/workspaces/" + ws,
      host = url + "/execution-host",
      run = created.agent_run.agent_run_id;
    const runUrl = "/agent-runs/" + run;
    const location = () => api(host);
    const op = async (action, options = {}) =>
      post(host, {
        action,
        generation: (await location()).generation,
        ...options,
      });
    const workerRoot = async (w) =>
      join(
        w.home,
        "runtime/worker/workspaces",
        ws + "-" + (await location()).generation,
        "files",
      );
    const workspace = await workerRoot(a);
    const session = query(
      "SELECT id FROM sessions WHERE workspace_id=?",
      idBuf(ws),
    )[0];
    const sid = Buffer.from(session.id)
      .toString("hex")
      .replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, "$1-$2-$3-$4-$5");
    assert.equal(created.workspace.container_ref, null);
    assert.deepEqual(await readdir(join(main, "runtime/worktrees")), []);
    const file = (name, path) => join(workspace, name, path);
    assert.equal(await text(file("alpha", "secret")), "copy me");
    assert.equal(await text(file("beta", "tracked.txt")), "committed");
    const events = async (r) =>
      (await api("/agent-runs/" + r + "/events")).events;
    const approval = (r) =>
      until("approval " + r, async () =>
        (await events(r)).find((e) => e.payload.type === "approval_requested"),
      );
    const pending = await approval(run);
    const attempt = pending.run_attempt_id;
    const slotPath = join(a.home, "data/worker", `agent-${attempt}.json`);
    const ready = JSON.parse(await text(slotPath)).attachment[1];
    const proc = `/proc/${ready.host_pid}`;
    assert.equal(await readlink(join(proc, "exe")), a.executable);
    assert.equal((await text(join(proc, "cmdline"))).split("\0")[1], "__aph");
    assert.equal((await text(file("alpha", "setup.txt"))).trim(), "ready");
    assert.ok(
      !JSON.stringify(await api(url + "/files/directory?path=alpha")).includes(
        "setup.txt",
      ),
    );
    if (!process.argv.includes("--no-mcp")) {
      await (
        await import("./remote-mcp.mjs")
      ).verifyWorkerBridge({
        worker: a,
        workspace,
        ws,
        run,
        main,
        base,
        api,
        post,
        dropResponse: (value) => {
          dropReply = value;
        },
      });
    }
    await writeFile(file("alpha", "result.txt"), "from Worker");
    await writeFile(join(workspace, ".lvk/local/note"), "local content");
    await op("sync");
    const preview = async () =>
      (await api(url + "/files/content?path=alpha/result.txt")).content;
    assert.equal(await preview(), "from Worker");
    const roots = (await api(url + "/files/directory")).entries.map(
      (e) => e.path,
    );
    assert.deepEqual(roots, [".lvk", "alpha", "beta"]);
    assert.equal(
      (await api(url + "/files/content?path=.lvk/local/note")).content,
      "local content",
    );
    await assert.rejects(api(url + "/files/content?path=alpha/secret"), /404/);
    await assert.rejects(
      api(url + "/files/content?path=.lvk/shared/secret"),
      /404/,
    );
    assert.ok(
      !JSON.stringify(await api(url + "/files/directory?path=alpha")).includes(
        "secret",
      ),
    );
    console.log(
      "PASS multiple Git checkouts, copies, baseline before Setup, approval, published preview",
    );
    const approve = (r, event) =>
      post("/agent-runs/" + r + "/approval", {
        ...identity(),
        approval_id: event.payload.data.approval_id,
        event_id: event.event_id,
        approved: true,
      });
    const waitFor = async (r, status) =>
      until(
        status + " " + r,
        async () => (await api("/agent-runs/" + r)).status === status,
      );
    const follow = (prompt = "FIXTURE_COMMAND") =>
      post("/sessions/" + sid + "/follow-up", { executor_config, prompt });
    const cancel = (r) =>
      post("/agent-runs/" + r + "/cancel", {
        ...identity(),
        reason: "isolated test",
      });
    const lock = join(
      repos[1].path,
      ".git/refs/heads/" + created.workspace.branch + ".lock",
    );
    await writeFile(lock, "busy");
    // Hold the upload response of a preceding progress call. APH traffic
    // must still reach Main while final collection queues behind progress.
    await writeFile(file("alpha", "prior.txt"), "earlier");
    const waiting = holdUpload();
    const progress = op("sync");
    const release = await Promise.race([
      waiting,
      progress.then(() => {
        throw Error("expected upload");
      }),
    ]);
    await writeFile(file("alpha", "final.txt"), "later");
    await approve(run, pending);
    await until(
      "terminal queued behind progress",
      async () =>
        (await location()).collecting_attempt_id === pending.run_attempt_id,
    );
    await assert.rejects(post(url + "/archive/prepare"));
    release();
    await progress;
    const failed = await until("partial publication", async () => {
      const state = await location();
      return state.collection_error && state;
    });
    assert.equal(failed.retry_attempt_id, pending.run_attempt_id);
    assert.equal(
      (await api(url + "/files/content?path=alpha/final.txt")).content,
      "later",
    );
    await assert.rejects(op("collect", { attempt_id: randomUUID() }));
    await waitFor(run, "succeeded");
    assert.equal(
      query(
        "SELECT count(*) n FROM repository_change_manifests WHERE id=?",
        idBuf(run),
      )[0].n,
      0,
    );
    assert.ok((await post(url + "/archive/prepare")).risk.uncollected);
    assert.equal(
      git(repos[0].path, "show", created.workspace.branch + ":result.txt"),
      "from Worker",
    );
    await rm(lock);
    const beforeRetry = git(file("alpha", "."), "rev-parse", "HEAD");
    const pendingEdit = file("alpha", "after-result");
    await writeFile(pendingEdit, "not part of the saved result");
    await op("collect", { attempt_id: failed.retry_attempt_id });
    assert.equal(git(file("alpha", "."), "rev-parse", "HEAD"), beforeRetry);
    assert.equal(await text(pendingEdit), "not part of the saved result");
    await rm(pendingEdit);
    assert.equal(
      query(
        "SELECT count(*) n FROM agent_run_attempts WHERE agent_run_id=?",
        idBuf(run),
      )[0].n,
      1,
    );
    console.log(
      "PASS partial collection, archive warning, retry without Agent launch",
    );
    await waitFor(run, "succeeded");

    // Upgrade a stopped Worker with a fresh inode. Keep a second Worker online.
    await a.stop();
    const runtime = join(a.home, "data/runtime");
    const audit = join(
      runtime,
      "native-audit/v1/sessions",
      sid.slice(0, 2),
      sid,
      "agent-runs",
      run,
      "attempts",
      attempt,
    );
    const retained = [
      join(a.home, "data/worker/identity.json"),
      slotPath,
      join(
        runtime,
        "host-events",
        `${attempt}-${ready.host_instance_id}.v1.jsonl`,
      ),
      join(audit, "manifest.json"),
      join(audit, "frames.jsonl"),
      file("alpha", "result.txt"),
    ];
    const before = await Promise.all(retained.map((path) => readFile(path)));
    await copyFile(workerSource, a.executable + ".next");
    await rename(a.executable + ".next", a.executable);
    await a.run();
    for (const [i, path] of retained.entries()) {
      assert.ok(
        before[i].length && before[i].equals(await readFile(path)),
        path,
      );
    }
    console.log(
      "PASS stopped single-file replacement preserves identity, Workspace, APH journal and audit",
    );
    const receipts = () =>
      query(
        "SELECT * FROM workspace_collections WHERE workspace_id=? ORDER BY id",
        idBuf(ws),
      );
    assert.ok(
      !query("PRAGMA table_info(workspace_collections)").some(
        (c) => c.name === "tree",
      ),
    );
    assert.equal(receipts().length, 1);
    assert.equal(
      query(
        "SELECT count(*) n FROM repository_change_manifests WHERE id=?",
        idBuf(run),
      )[0].n,
      2,
    );
    const heads = JSON.parse(receipts()[0].heads);
    const signatures = (path, ref) =>
      git(path, "log", "-1", "--format=%an <%ae> / %cn <%ce>", ref);
    for (const r of repos) {
      assert.equal(
        heads[r.id],
        git(r.path, "rev-parse", created.workspace.branch),
      );
      assert.notEqual(heads[r.id], git(r.path, "rev-parse", "main"));
      assert.equal(signatures(r.path, heads[r.id]), signatures(r.path, "main"));
    }
    console.log("PASS Worker commits match both Main repository identities");
    assert.equal(asId(receipts()[0].request_id), pending.run_attempt_id);
    if (linked_issue) {
      const inspect = (target) =>
        post("/repository/read", {
          project_id: linked_issue.remote_project_id,
          repository_id: repos[0].id,
          target,
          operation: {
            kind: "read",
            path: "result.txt",
            start_line: 1,
            end_line: 1,
          },
        });
      const ref = heads[repos[0].id];
      const result = await inspect({ mode: "commit", ref });
      assert.equal(result.source_head, ref);
      assert.equal(result.items[0].lines[0], "from Worker");
      await assert.rejects(
        inspect({ mode: "workspace", workspace_id: ws }),
        /Worker Workspace targets are unsupported/,
      );
      console.log(
        "PASS Main reads the collected SHA and refuses a Worker Workspace target",
      );
    }
    await assert.rejects(
      post(runUrl + "/retry", {
        ...identity(),
        mode: "restart",
        run_attempt_id: randomUUID(),
      }),
    );
    console.log(
      "PASS successful Run, all heads and Run-keyed manifests, Retry rejected",
    );
    if (!process.argv.includes("--no-browser")) {
      const { verifyWorkspace } = await import("./workspace-browser.mjs");
      await verifyWorkspace({
        base,
        api,
        workspace: ws,
        session: sid,
        worker: a.id,
      });
    }
    const processes = await post(url + "/execution/dev-server/start");
    assert.equal(processes.length, 1);
    const processUrl = "/execution-processes/" + processes[0].id;
    await scriptLog(processUrl, "phase3-dev-ready");
    if (process.argv.includes("--faults")) {
      await stop(server);
      server = await startMain();
      await a.online(true);
      await b.online(true);
      assert.equal((await api(processUrl)).status, "running");
      await scriptLog(processUrl, "phase3-dev-ready");
    }
    await post(processUrl + "/stop");
    await until(
      "DevServer stopped",
      async () => (await api(processUrl)).status !== "running",
    );
    console.log("PASS Worker DevServer start, raw log and stop");
    if (process.argv.includes("--faults")) {
      await scripts(setup, "echo isolated-crash; exit 9");
      const [dead] = await post(url + "/execution/dev-server/start");
      await until(
        "isolated DevServer failure",
        async () =>
          (await api("/execution-processes/" + dead.id)).status === "failed",
      );
      await scripts(setup);
      await op("sync");
      console.log(
        "PASS DevServer observation after Main restart and Worker remains available after DevServer failure",
      );
    }
    const alphaIdentity = "/repos/" + repos[0].id + "/git-identity";
    git(repos[0].path, "config", "--unset", "user.name");
    git(repos[0].path, "config", "--unset", "user.email");
    const second = (await follow()).agent_run_id;
    await approval(second);
    const alpha = join(workspace, "alpha");
    const directCommit = (...args) =>
      execFileSync("git", ["commit", ...args], {
        cwd: alpha,
        env: environment(a.home),
        stdio: "pipe",
      });
    assert.throws(
      () => directCommit("--allow-empty", "-qm", "must fail"),
      /empty ident name/,
    );
    assert.equal(git(alpha, "rev-parse", "HEAD"), heads[repos[0].id]);
    console.log(
      "PASS cleared Main identity masks previous and Worker defaults",
    );
    const beforeCancel = (await location()).last_synced_at;
    await a.stop();
    await assert.rejects(cancel(second));
    await assert.rejects(op("sync"));
    assert.ok((await post(url + "/archive/prepare")).risk.offline);
    assert.equal(await preview(), "from Worker");
    await a.run();
    await cancel(second);
    await waitFor(second, "cancelled");
    assert.equal((await location()).last_synced_at, beforeCancel);
    assert.equal(receipts().length, 1);
    assert.equal(
      query(
        "SELECT count(*) n FROM repository_change_manifests WHERE id=?",
        idBuf(second),
      )[0].n,
      0,
    );
    assert.equal(
      (await events(second)).filter(
        (e) => e.payload.type === "approval_requested",
      ).length,
      1,
    );
    console.log(
      "PASS new Run same Session, Worker restart, cancellation without collection",
    );
    const revised = { name: "Revised", email: "revised@example.invalid" };
    await api(alphaIdentity, "PUT", revised);
    assert.deepEqual(await api(alphaIdentity), revised);
    if (!process.argv.includes("--short")) {
      const collected = (id) =>
        receipts().filter((receipt) => asId(receipt.request_id) === id).length;
      const old = (await approval(second)).run_attempt_id;
      assert.equal(collected(old), 0);
      const next = randomUUID();
      await post("/agent-runs/" + second + "/retry", {
        ...identity(),
        mode: "resume",
        run_attempt_id: next,
      });
      const more = await until("second approval", async () =>
        (await events(second)).find(
          (e) =>
            e.payload.type === "approval_requested" &&
            e.run_attempt_id === next,
        ),
      );
      assert.equal(collected(next), 0);
      git(alpha, "reset", "--soft", "HEAD~1");
      directCommit("-qm", "Manual Worker rewrite");
      const rewritten = git(alpha, "rev-parse", "HEAD");
      const expected = `${revised.name} <${revised.email}>`;
      assert.equal(signatures(alpha, rewritten), expected + " / " + expected);
      await post("/agent-runs/" + second + "/approval", {
        ...identity(),
        approval_id: more.payload.data.approval_id,
        event_id: more.event_id,
        approved: false,
        reason: "Denied by test",
      });
      await waitFor(second, "succeeded");
      assert.equal(
        git(repos[0].path, "rev-parse", created.workspace.branch),
        rewritten,
      );
      assert.equal(collected(next), 1);
      assert.equal(
        query(
          "SELECT count(*) n FROM repository_change_manifests WHERE id=?",
          idBuf(second),
        )[0].n,
        1,
      );
      console.log(
        "PASS cancelled Run retry, denial and non-fast-forward manual commit",
      );
      const third = (await follow("P3_WAIT_FOR_STEER")).agent_run_id;
      await waitFor(third, "running");
      await post("/agent-runs/" + third + "/steer", {
        ...identity(),
        content: "Ask scope",
      });
      const q = await until("blocking question", async () =>
        (await events(third)).find((e) => e.payload.type === "input_requested"),
      );
      await post("/agent-runs/" + third + "/input", {
        ...identity(),
        event_id: q.event_id,
        input_id: q.payload.data.input_id,
        content: "All",
      });
      await a.stop();
      await sleep(4000);
      assert.notEqual((await api("/agent-runs/" + third)).status, "succeeded");
      await a.run();
      await waitFor(third, "succeeded");
      assert.equal(
        query(
          "SELECT count(*) n FROM repository_change_manifests WHERE id=?",
          idBuf(third),
        )[0].n,
        0,
      );
      assert.equal(
        (await events(third)).filter(
          (e) =>
            e.payload.type === "lifecycle_changed" &&
            e.payload.data.status === "succeeded",
        ).length,
        1,
      );
      console.log(
        "PASS steering, question, answer, offline end, journal replay and unchanged Run",
      );
      const fourth = (await follow()).agent_run_id;
      const gate = await approval(fourth);
      const record = join(
        a.home,
        "data/worker/agent-" + gate.run_attempt_id + ".json",
      );
      const slot = JSON.parse(await text(record));
      const pid = slot.attachment[1].host_pid;
      assert.ok(
        (await text("/proc/" + pid + "/environ"))
          .split("\0")
          .includes("LVK_INSTANCE_DIR=" + a.home),
      );
      if (process.argv.includes("--faults")) {
        // Simulate missing identity evidence, independently of Journal damage.
        await a.stop();
        slot.descendants.push({
          pid,
          boot_id: "00000000-0000-0000-0000-000000000000",
          start_ticks: 0,
        });
        await writeFile(record, JSON.stringify(slot));
      }
      process.kill(pid, "SIGKILL");
      if (process.argv.includes("--faults")) await a.run();
      await until("APH crash", async () =>
        ["crashed", "audit_failed", "failed"].includes(
          (await api("/agent-runs/" + fourth)).status,
        ),
      );
      assert.equal(collected(gate.run_attempt_id), 0);
      console.log("PASS APH disappearance, no automatic collection");
      if (process.argv.includes("--faults")) {
        assert.match(
          JSON.stringify(await events(fourth)),
          /Stop unconfirmed.*missing descendant identity/,
        );
        const damaged = (await follow("P3_WAIT_FOR_STEER")).agent_run_id;
        await waitFor(damaged, "running");
        await post("/agent-runs/" + damaged + "/steer", {
          ...identity(),
          content: "Ask scope",
        });
        const prompt = await until("question before journal damage", async () =>
          (await events(damaged)).find(
            (e) => e.payload.type === "input_requested",
          ),
        );
        await post("/agent-runs/" + damaged + "/input", {
          ...identity(),
          event_id: prompt.event_id,
          input_id: prompt.payload.data.input_id,
          content: "All",
        });
        await a.stop();
        await sleep(4000);
        const folder = join(a.home, "data/runtime/host-events");
        const journal = join(
          folder,
          (await readdir(folder)).find((name) =>
            name.startsWith(prompt.run_attempt_id),
          ),
        );
        const lines = (await text(journal)).split("\n");
        assert.ok(lines.length > 3);
        lines[1] = "{broken";
        await writeFile(journal, lines.join("\n"));
        await a.run();
        await waitFor(damaged, "crashed");
        assert.match(JSON.stringify(await events(damaged)), /Journal/);
        assert.equal(collected(prompt.run_attempt_id), 0);
        assert.ok((await post(url + "/archive/prepare")).risk.uncollected);
        assert.ok(existsSync(journal));
        console.log(
          "PASS corrupt journal retained, crash and archive admission",
        );
      }
    }
    if (process.argv.includes("--faults")) {
      const failedRun = (await follow("P3_FAIL")).agent_run_id;
      const pendingFailure = await approval(failedRun);
      const sha = git(repos[0].path, "rev-parse", created.workspace.branch);
      await writeFile(file("alpha", "failed-work.txt"), "uncommitted");
      await stop(server);
      server = await startMain();
      await a.online(true);
      await b.online(true);
      const beforeFailure = (await location()).last_synced_at;
      await approve(failedRun, pendingFailure);
      await waitFor(failedRun, "failed");
      assert.equal((await location()).last_synced_at, beforeFailure);
      await op("sync");
      assert.equal(
        git(repos[0].path, "rev-parse", created.workspace.branch),
        sha,
      );
      assert.equal(
        (await api(url + "/files/content?path=alpha/failed-work.txt")).content,
        "uncommitted",
      );
      assert.equal(
        query(
          "SELECT count(*) n FROM repository_change_manifests WHERE id=?",
          idBuf(failedRun),
        )[0].n,
        0,
      );
      assert.notEqual(
        asId(receipts().at(-1).request_id),
        pendingFailure.run_attempt_id,
      );
      assert.equal(
        (await events(failedRun)).filter(
          (e) => e.payload.type === "approval_requested",
        ).length,
        1,
      );
      console.log(
        "PASS Main restart during approval, provider failure and uncommitted final tree",
      );
    }
    if (process.argv.includes("--faults")) {
      // Hold an earlier progress upload to stop after saving success but
      // before finalize. Then hold the final snapshot upload itself.
      for (const before of [true, false]) {
        const id = (await follow()).agent_run_id;
        const gate = await approval(id);
        const attempt_id = gate.run_attempt_id;
        const count = receipts().length;
        const last = (await location()).last_synced_at;
        await writeFile(file("alpha", "interruption"), attempt_id);
        const held = holdUpload();
        const prior = before ? op("sync") : null;
        if (before) await Promise.race([held, prior]);
        await approve(id, gate);
        const release = await held;
        await until(
          "success persisted",
          async () => (await location()).collecting_attempt_id === attempt_id,
        );
        assert.equal(
          Object.hasOwn(
            JSON.parse(
              await readFile(join(workspace, "../coding.json"), "utf8"),
            ).state,
            "final",
          ),
          !before,
        );
        const interrupted = prior && assert.rejects(prior);
        const exited = once(server, "exit");
        server.kill("SIGKILL");
        await exited;
        release();
        await interrupted;
        server = await startMain();
        await a.online(true);
        await b.online(true);
        await waitFor(id, "succeeded");
        const state = await location();
        assert.match(state.collection_error, /interrupted/);
        assert.equal(state.last_synced_at, last);
        assert.equal(receipts().length, count);
        assert.equal(
          Object.hasOwn(
            JSON.parse(
              await readFile(join(workspace, "../coding.json"), "utf8"),
            ).state,
            "final",
          ),
          !before,
        );
        if (before) {
          const checkout = file("alpha", ".");
          const head = git(checkout, "rev-parse", "HEAD");
          await op("collect", { attempt_id });
          assert.equal(git(checkout, "rev-parse", "HEAD"), head);
          assert.equal(await text(file("alpha", "interruption")), attempt_id);
          assert.equal(asId(receipts().at(-1).request_id), attempt_id);
        } else {
          const next = (await follow()).agent_run_id;
          await approval(next);
          await cancel(next);
          await waitFor(next, "cancelled");
          await assert.rejects(op("collect", { attempt_id }));
        }
        assert.equal(
          (await events(id)).filter(
            (e) =>
              e.payload.type === "lifecycle_changed" &&
              e.payload.data.status === "succeeded",
          ).length,
          1,
        );
      }
      console.log(
        "PASS Main killed before and after finalize, no automatic retry, manual retry and supersession",
      );
    }
    await op("refresh-base");
    await stop(server);
    server = await startMain();
    await a.online(true);
    await b.online(true);
    assert.equal(await preview(), "from Worker");
    console.log("PASS offline reads, mutation rejection and cold restart");
    const store = join(
      main,
      "runtime/workspace-snapshots",
      ws,
      String((await location()).generation),
    );
    await rm(join(store, "refs/lvk/published"));
    await op("sync");
    assert.equal(await preview(), "from Worker");
    console.log("PASS recovery from missing public ref");
    const publicStore = async () =>
      join(
        main,
        "runtime/workspace-snapshots",
        ws,
        String((await location()).generation),
      );
    // Record a blob unique to an earlier snapshot. Check all objects, even
    // unreachable ones, at both ends of the destination's initial sync.
    const history = async (root) => {
      const store = await publicStore();
      const path = join(root, ".lvk/local/past");
      await writeFile(path, randomUUID());
      await op("sync");
      const blob = git(
        store,
        "rev-parse",
        "refs/lvk/published:.lvk/local/past",
      );
      await rm(path);
      await op("sync");
      const tree = git(store, "rev-parse", "refs/lvk/published^{tree}");
      assert.ok(
        Number(git(store, "rev-list", "--count", "refs/lvk/published")) > 1,
      );
      return async (next) => {
        for (const [dir, ref] of [
          [join(next, "../sync.git"), "refs/lvk/tip"],
          [await publicStore(), "refs/lvk/published"],
        ]) {
          const rootCommit = git(dir, "rev-list", "--max-parents=0", ref);
          assert.equal(git(dir, "rev-parse", rootCommit + "^{tree}"), tree);
          assert.ok(
            !git(
              dir,
              "cat-file",
              "--batch-all-objects",
              "--batch-check=%(objectname)",
            ).includes(blob),
          );
        }
      };
    };
    const snapshotFault = process.argv.includes("--snapshot-fault");
    if (snapshotFault) {
      const fifo = file("alpha", "unreadable-pipe");
      execFileSync("mkfifo", [fifo]);
      await writeFile(file("alpha", "stale-only"), "old snapshot");
      await op("sync");
      assert.equal((await location()).sync_warning, null);
      await rm(fifo);
      await op("sync");
      assert.equal((await location()).sync_warning, null);
      await writeFile(join(store, "refs/lvk/published.lock"), "held");
    }
    await writeFile(file("alpha", "uncommitted"), "move me");
    await rm(file("beta", "tracked.txt"));
    const move = async (destination, rescue = false) =>
      process.argv.includes("--no-browser")
        ? op("relocate", {
            execution_host_id: destination,
            confirm_loss: rescue,
          })
        : (await import("./workspace-browser.mjs")).verifyMove({
            base,
            api,
            workspace: ws,
            destination,
            rescue,
          });
    let checkNormal;
    if (process.argv.includes("--faults")) {
      const beta = file("beta", ".");
      git(beta, "commit", "--allow-empty", "-qm", "before relocation");
      await writeFile(lock, "busy");
      await assert.rejects(move(b.id), /lock/);
      await rm(lock);
      assert.equal((await location()).execution_host_id, a.id);
      assert.equal(await text(file("alpha", "uncommitted")), "move me");
      console.log("PASS development Git collection failure aborts relocation");
      const block = join(environment(b.home).HOME, "hold-setup");
      await writeFile(block, "block");
      await assert.rejects(
        op("relocate", { execution_host_id: b.id }),
        /script failed/,
      );
      assert.equal((await location()).execution_host_id, a.id);
      assert.notEqual((await location()).sync_status, "moving");
      assert.equal(await text(file("alpha", "uncommitted")), "move me");
      await rm(block);
      // Disconnect the destination during its next Setup so that discard
      // cannot remove the incomplete generation.
      await scripts('echo "$PWD" > "$HOME/building"; sleep 30; exit 1');
      const rejected = assert.rejects(
        op("relocate", { execution_host_id: b.id }),
      );
      const marker = join(environment(b.home).HOME, "building");
      await until("destination Setup", () => existsSync(marker));
      const abandonedCheckout = (await text(marker)).trim();
      await b.stop();
      await rejected;
      await scripts(setup);
      await writeFile(file("alpha", "later-edit"), "after failure");
      checkNormal = await history(workspace);
      await b.run();
      const unreadable = file("alpha", "unreadable");
      await writeFile(unreadable, "private");
      await chmod(unreadable, 0);
      const warnings = await move(b.id);
      assert.match(
        warnings.join("\n"),
        /alpha\/unreadable: .*ermission denied/,
      );
      assert.ok(!existsSync(join(await workerRoot(b), "alpha/unreadable")));
      assert.ok(existsSync(abandonedCheckout));
      assert.notEqual(abandonedCheckout, join(await workerRoot(b), "alpha"));
      assert.equal(
        await text(join(await workerRoot(b), "alpha/later-edit")),
        "after failure",
      );
      console.log(
        "PASS destination Setup failure preserves source and retries placement",
      );
    } else if (snapshotFault) {
      const warnings = await move(b.id);
      assert.ok(warnings.some((w) => w.includes("Snapshot")));
    } else {
      checkNormal = await history(workspace);
      await move(b.id);
    }
    const moved = await workerRoot(b);
    await checkNormal?.(moved);
    await assert.rejects(follow());
    assert.deepEqual(await readdir(join(main, "runtime/worktrees")), []);
    assert.ok(!existsSync(workspace));
    if (snapshotFault) {
      assert.equal(await text(join(moved, "beta/tracked.txt")), "committed");
      assert.ok(!existsSync(join(moved, "alpha/stale-only")));
      assert.ok(!existsSync(join(moved, "alpha/uncommitted")));
      console.log(
        "PASS silent FIFO exclusion and failed normal sync skips stale snapshot",
      );
    } else {
      assert.ok(!existsSync(join(moved, "beta/tracked.txt")));
      assert.equal(await text(join(moved, "alpha/uncommitted")), "move me");
    }
    await move("main");
    const local = (await api(url)).container_ref;
    if (!snapshotFault)
      assert.equal(await text(join(local, ".lvk/local/note")), "local content");
    if (process.argv.includes("--faults")) {
      const stores = join(main, "runtime/workspace-snapshots");
      const keep = [join(stores, ws, "0"), join(stores, randomUUID(), "1")];
      for (const path of keep) await mkdir(path, { recursive: true });
      const note = join(local, ".lvk/local/note");
      const block = join(environment(a.home).HOME, "hold-setup");
      await writeFile(block, "block");
      for (const fault of ["setup", "restart", "cleanup"]) {
        await writeFile(note, fault);
        const held = holdUpload();
        const pending = move(a.id);
        const release = await Promise.race([held, pending]);
        const [source] = query(
          "SELECT generation FROM workspace_assignments WHERE workspace_id=?",
          idBuf(ws),
        );
        const path = join(stores, ws, String(source.generation));
        assert.equal(git(path, "show", "refs/lvk/tip:.lvk/local/note"), fault);
        const rejected = assert.rejects(
          pending,
          fault === "restart" ? undefined : /script failed/,
        );
        if (fault === "restart") {
          const exited = once(server, "exit");
          server.kill("SIGKILL");
          await exited;
        } else if (fault === "cleanup") {
          await rm(path, { recursive: true });
          await writeFile(path, "blocked");
        }
        release();
        await rejected;
        if (fault === "restart") {
          server = await startMain();
          await a.online(true);
          await b.online(true);
        }
        if (fault === "cleanup") await cleanupWarning(path);
        assert.equal(existsSync(path), fault === "cleanup");
        assert.ok(keep.every(existsSync));
        assert.equal(await text(note), fault);
        assert.equal((await location()).execution_host_id, "main");
      }
      await rm(block);
      await writeFile(note, "latest");
      console.log(
        "PASS provisional Main snapshots after Setup failure, restart and cleanup warning",
      );
    }
    await move(a.id);
    assert.ok(!existsSync(local));
    console.log("PASS all three relocation directions");
    const orphan = await workerRoot(a);
    if (process.argv.includes("--faults"))
      assert.equal(await text(join(orphan, ".lvk/local/note")), "latest");
    const [fresh] = query(
      "SELECT s.id FROM sessions s JOIN workspace_assignments w ON w.workspace_id=s.workspace_id AND s.assignment_generation=w.generation WHERE s.workspace_id=?",
      idBuf(ws),
    );
    const checkOffline = await history(orphan);
    const oldBranch = git(join(orphan, "alpha"), "branch", "--show-current");
    const oldStore = await publicStore();
    const oldRef = git(oldStore, "rev-parse", "refs/lvk/published");
    let offlineHead;
    if (process.argv.includes("--snapshot-fault")) {
      const store = join(
        main,
        "runtime/workspace-snapshots",
        ws,
        String((await location()).generation),
      );
      const reference = join(store, "refs/lvk/published");
      const prior = await text(reference);
      const { agent_run_id: id } = await post(
        "/sessions/" + asId(fresh.id) + "/follow-up",
        { executor_config, prompt: "FIXTURE_COMMAND" },
      );
      const gate = await approval(id);
      const checkout = join(orphan, "alpha");
      await writeFile(join(checkout, "after-publication"), "committed later");
      git(checkout, "add", "after-publication");
      git(checkout, "commit", "-qm", "post snapshot");
      await writeFile(reference + ".lock", "held");
      await approve(id, gate);
      await waitFor(id, "succeeded");
      assert.equal(await text(reference), prior);
      assert.ok((await location()).final_sync_error);
      assert.equal(asId(receipts().at(-1).request_id), gate.run_attempt_id);
      offlineHead = git(checkout, "rev-parse", "HEAD");
      assert.equal(
        git(repos[0].path, "rev-parse", created.workspace.branch),
        offlineHead,
      );
      await rm(reference + ".lock");
    }
    let abandoned;
    if (!process.argv.includes("--short")) {
      const { agent_run_id: id } = await post(
        "/sessions/" + asId(fresh.id) + "/follow-up",
        { executor_config, prompt: "FIXTURE_COMMAND" },
      );
      await approval(id);
      const [dev] = await post(url + "/execution/dev-server/start");
      const processUrl = "/execution-processes/" + dev.id;
      await until(
        "active script before rescue",
        async () =>
          (await api(processUrl)).status === "running" &&
          existsSync(join(a.home, "data/worker/script-" + dev.id, "logs")),
      );
      abandoned = { run: id, processUrl, receipts: receipts().length };
    }
    await a.stop();
    await assert.rejects(op("relocate", { execution_host_id: b.id }));
    await writeFile(join(orphan, "alpha/unsynced"), "orphan");
    if (process.argv.includes("--faults")) {
      const block = join(environment(b.home).HOME, "hold-setup");
      const retry = () =>
        op("relocate", { execution_host_id: b.id, confirm_loss: true });
      await writeFile(block, "block");
      await assert.rejects(retry(), /script failed/);
      await rm(block);
      assert.equal((await location()).sync_status, "revoked");
      assert.ok((await post(url + "/archive/prepare")).risk.offline);
      const held = holdUpload();
      const interrupted = retry();
      const release = await Promise.race([held, interrupted]);
      const rejected = assert.rejects(interrupted);
      const exited = once(server, "exit");
      server.kill("SIGKILL");
      await exited;
      release();
      await rejected;
      server = await startMain();
      await b.online(true);
      assert.equal((await location()).sync_status, "revoked");
      assert.equal(git(oldStore, "rev-parse", "refs/lvk/published"), oldRef);
      await a.run();
      await assert.rejects(op("sync"));
      await assert.rejects(
        post("/sessions/" + asId(fresh.id) + "/follow-up", {
          executor_config,
          prompt: "FIXTURE_COMMAND",
        }),
      );
      await a.stop();
      console.log(
        "PASS failed offline Setup and Main interruption preserve revocation and the published snapshot",
      );
    }
    await move(b.id, true);
    await checkOffline(await workerRoot(b));
    console.log(
      "PASS parentless transfer, historical blobs absent on Worker and Main",
    );
    if (offlineHead) {
      const checkout = join(await workerRoot(b), "alpha");
      assert.equal(git(checkout, "rev-parse", "HEAD"), offlineHead);
      assert.ok(!existsSync(join(checkout, "after-publication")));
      assert.match(
        git(checkout, "diff", "--name-status"),
        /D\s+after-publication/,
      );
      console.log(
        "PASS locked final snapshot, formal Git receipt and offline restoration of older published content",
      );
    }
    await a.run();
    assert.ok(existsSync(orphan));
    assert.equal((await location()).execution_host_id, b.id);
    if (abandoned) {
      assert.equal(
        (await api("/agent-runs/" + abandoned.run)).status,
        "crashed",
      );
      assert.equal((await api(abandoned.processUrl)).status, "failed");
      assert.equal(receipts().length, abandoned.receipts);
      await assert.rejects(cancel(abandoned.run));
      console.log(
        "PASS lost running Agent and DevServer, old Worker reconnect fenced",
      );
    }
    if (process.argv.includes("--faults")) {
      assert.deepEqual(await move(a.id), []);
      const next = await workerRoot(a);
      assert.notEqual(next, orphan);
      assert.equal(await text(join(orphan, "alpha/unsynced")), "orphan");
      assert.ok(!existsSync(join(next, "alpha/unsynced")));
      const checkout = join(next, "alpha");
      assert.notEqual(git(checkout, "branch", "--show-current"), oldBranch);
      const [session] = query(
        "SELECT s.id FROM sessions s JOIN workspace_assignments a ON a.workspace_id=s.workspace_id AND s.assignment_generation=a.generation WHERE a.workspace_id=?",
        idBuf(ws),
      );
      const { agent_run_id: id } = await post(
        "/sessions/" + asId(session.id) + "/follow-up",
        { executor_config, prompt: "FIXTURE_COMMAND" },
      );
      const gate = await approval(id);
      await writeFile(join(checkout, "new-generation"), "fresh");
      await approve(id, gate);
      await waitFor(id, "succeeded");
      assert.equal(
        git(repos[0].path, "rev-parse", created.workspace.branch),
        git(checkout, "rev-parse", "HEAD"),
      );
      assert.equal(asId(receipts().at(-1).request_id), gate.run_attempt_id);
      await move(b.id);
      assert.ok(existsSync(orphan) && !existsSync(next));
      console.log(
        "PASS new generation on former Worker, isolated old checkout, collection to original Main branch",
      );
    }
    const final = await workerRoot(b);
    const hold = join(final, "alpha/hold-archive");
    await writeFile(hold, "do not delete");
    const token = await post(url + "/archive/prepare");
    const finalStore = join(
      main,
      "runtime/workspace-snapshots",
      ws,
      String((await location()).generation),
    );
    assert.ok(existsSync(finalStore));
    dropAfterDeletion = join(final, "..");
    await assert.rejects(post(url + "/archive/confirm", token));
    assert.equal(dropAfterDeletion, null);
    await until(
      "archive after lost reply",
      async () => (await api(url)).archived,
    );
    assert.ok(!existsSync(finalStore));
    assert.ok(!existsSync(final));
    for (const r of repos) {
      const bare = join(b.home, "runtime/worker/repositories", r.id + ".git");
      assert.ok(git(bare, "rev-parse", "refs/lvk/cache"));
      assert.ok(git(r.path, "rev-parse", created.workspace.branch));
    }
    assert.ok(existsSync(orphan));
    assert.ok((await api(url)).archived);
    assert.ok(receipts().length >= 1);
    await b.stop();
    await api(url, "PUT", { archived: false });
    assert.equal((await location()).execution_host_id, "main");
    assert.equal((await api(url)).archived, false);
    console.log(
      "PASS offline relocation, archive preserves receipts, restore on Main",
    );
    await b.run();
    if (process.argv.includes("--browser-create"))
      await (
        await import("./workspace-browser.mjs")
      ).verifyCreate({ base, api, worker: b.id, repo: repos[0] });
  }
} catch (error) {
  console.error(logs.slice(-8000));
  if (db)
    for (const table of [
      "agent_runs",
      "agent_run_attempts",
      "execution_processes",
      "workspace_assignments",
    ]) {
      console.error(
        table,
        db
          .prepare("SELECT * FROM " + table)
          .all()
          .map((row) =>
            Object.fromEntries(
              Object.entries(row).filter(([k]) =>
                [
                  "status",
                  "remote_terminal",
                  "collection_error",
                  "pending",
                  "generation",
                  "exit_code",
                ].includes(k),
              ),
            ),
          ),
      );
    }
  throw error;
} finally {
  db?.close();
  for (const socket of sockets) socket.destroy();
  proxy?.close();
  await Promise.all(children.map(stop));
  // Detached APHs survive server shutdown by design. Limit cleanup to
  // this fixture's exact disposable instance markers.
  const owned = new Set(
    ["main", "A", "B"].map((home) => "LVK_INSTANCE_DIR=" + join(root, home)),
  );
  for (const pid of await readdir("/proc")) {
    if (!/^\d+$/.test(pid)) continue;
    const env = await text("/proc/" + pid + "/environ").catch(() => "");
    if (env.split("\0").some((x) => owned.has(x))) {
      try {
        process.kill(Number(pid), "SIGKILL");
      } catch (e) {
        if (e.code !== "ESRCH") throw e;
      }
    }
  }
  await rm(root, { recursive: true, force: true });
}
