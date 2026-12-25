// Run from the repository root after building server, lvk-mcp and local-web.
import { chromium, expect } from "@playwright/test";
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { randomUUID as uuid } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { isolatedEnvironment } from "../server/fixtures/issue-comments-env.mjs";

const sandbox = await mkdtemp(path.join(tmpdir(), "history-"));
const instance = path.join(sandbox, "instance");
await mkdir(instance);
const binary = path.resolve(
  process.env.LVK_TEST_SERVER ?? "target/debug/server",
);
const database = path.join(instance, "data/db.v2.sqlite");
const env = {
  ...isolatedEnvironment(process.env, instance, process.cwd()),
  HOME: sandbox,
  LVK_REQUIRE_ISOLATED_INSTANCE: "1",
  DATABASE_URL: "sqlite://" + database,
  RUST_LOG: "error",
  VIBE_KANBAN_AGENT_PROCESS_HOST: path.join(
    path.dirname(binary),
    "agent-process-host",
  ),
};
const server = spawn(binary, [], {
  env,
  stdio: ["ignore", "ignore", "inherit"],
});
let base, mcp, db, browser, page;
const output = process.env.LVK_HISTORY_SCREENSHOTS;
async function capture(name) {
  if (output && page)
    await page.screenshot({ path: path.join(output, name + ".png") });
}
async function api(url, body, method = body ? "POST" : "GET") {
  const r = await fetch(base + "/api/" + url, {
    method,
    headers: { "x-lvk-csrf": "local", "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const result = await r.json();
  assert.ok(
    r.ok && result.success !== false,
    JSON.stringify(result).slice(0, 300),
  );
  return result.data ?? result;
}
try {
  for (let i = 0; i < 150; i++) {
    assert.equal(server.exitCode, null);
    try {
      const port = JSON.parse(
        await readFile(path.join(instance, "ports/vibe-kanban.port"), "utf8"),
      ).main_port;
      base = "http://127.0.0.1:" + port;
      if ((await fetch(base + "/api/info")).ok) break;
    } catch {}
    await delay(200);
  }
  const configure = async (language, theme) => {
    const info = await api("info");
    return api(
      "config",
      {
        expected_revision: info.revision,
        config: {
          ...info.config,
          language,
          theme,
          disclaimer_acknowledged: true,
          onboarding_acknowledged: true,
        },
      },
      "PUT",
    );
  };
  await configure("EN", "LIGHT");
  const project = async (key) =>
    (await api("local/v1/projects", { name: key, key, color: "#6366f1" })).id;
  const a = await project("HISTORY"),
    b = await project("OTHER");
  async function issues(project_id, count) {
    const status_id = (
      await api("local/v1/fallback/project_statuses?project_id=" + project_id)
    ).project_statuses[0].id;
    const rows = [];
    for (let i = 0; i < count; i++)
      rows.push(
        await api("local/v1/issues", {
          project_id,
          status_id,
          title: "Answer validation " + (i + 1),
          description: "",
          sort_order: i,
          extension_metadata: {},
        }),
      );
    return rows;
  }
  const group = await issues(a, 20),
    [other] = await issues(b, 1);
  const repo = uuid(),
    workspace = uuid(),
    dir = path.join(instance, "engine");
  await mkdir(dir);
  const git = (...args) =>
    execFileSync("git", args, { cwd: dir, env, encoding: "utf8" }).trim();
  git("init", "-b", "main");
  async function commit(line, file = "answer.txt") {
    await writeFile(path.join(dir, file), line + "\n");
    git("add", file);
    git(
      "-c",
      "user.name=Fixture",
      "-c",
      "user.email=fixture@example.com",
      "commit",
      "-m",
      "No manifest in body",
    );
    return git("rev-parse", "HEAD");
  }
  const before = await commit("old answer"),
    source = await commit("recorded answer"),
    later = await commit("future answer", "other.txt");
  db = new DatabaseSync(database);
  db.exec("PRAGMA busy_timeout=5000");
  const blob = (id) => Buffer.from(id.replaceAll("-", ""), "hex");
  db.prepare(
    "INSERT INTO repos(id,path,name,display_name) VALUES(?,?,'engine','engine')",
  ).run(blob(repo), dir);
  db.prepare(
    "INSERT INTO project_repos(id,project_id,repo_id) VALUES(?,?,?)",
  ).run(blob(uuid()), blob(a), blob(repo));
  db.prepare(
    "INSERT INTO workspaces(id,branch,archived) VALUES(?,'main',1)",
  ).run(blob(workspace));
  db.prepare(
    "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
  ).run(blob(workspace), blob(b), blob(other.id));
  function add(n, task_id, extra = {}) {
    const m = {
      version: 1,
      task_id,
      event_id: uuid(),
      repository_id: repo,
      workspace_id: workspace,
      created_at: new Date(Date.UTC(2026, 11, 10, 16, -n * 21)).toISOString(),
      summary:
        [
          "Preserve answers across retries",
          "Resolve the race at Run completion",
          "Keep response matching independent of logs",
        ][n % 3] +
        " · " +
        n,
      goal: "Verify when an asynchronous answer is accepted.",
      changed_paths: ["answer.txt"],
      base_commit: before,
      source_commit: source,
      behavioral_changes: ["Retain the accepted answer after a retry."],
      decisions: [
        {
          decision: "Use the recorded event",
          rationale:
            "Reading the conversation again can miss an answer during shutdown.",
        },
      ],
      tests: [
        {
          result: "passed",
          command: "cargo test",
          summary: "Request lifecycle",
        },
      ],
      ...extra,
    };
    db.prepare("INSERT INTO repository_change_manifests VALUES(?,?,?,?)").run(
      blob(repo),
      blob(m.event_id),
      blob(workspace),
      JSON.stringify(m),
    );
    return m;
  }
  const records = Array.from({ length: 7 }, (_, i) => add(i, group[i % 3].id));
  const absent = add(8, null),
    deleted = add(9, uuid());
  const key = ({ repository_id, event_id }) => ({ repository_id, event_id });
  const search = (id, body) =>
    api("projects/" + id + "/change-manifests/search", body);
  assert.deepEqual((await search(a, {})).items.map(key), records.map(key));
  assert.deepEqual(
    (await search(b, { manifests: records.map(key), include_details: true }))
      .items,
    [],
  );
  assert.deepEqual(
    (await search(a, { manifests: [absent, deleted].map(key) })).items,
    [],
  );
  assert.equal(
    db.prepare("SELECT count(*) n FROM repository_change_manifests").get().n,
    9,
  );
  const session = uuid();
  db.prepare(
    "INSERT INTO sessions(id,workspace_id,executor) VALUES(?,?,'CODEX')",
  ).run(blob(session), blob(workspace));
  db.prepare(
    "INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope) VALUES(?,?,?,?,?,?,1,1,'CODEX:default','codex','shared_workspace','/private','succeeded','{}')",
  ).run(
    blob(records[0].event_id),
    blob(session),
    blob(workspace),
    blob(uuid()),
    uuid(),
    blob(uuid()),
  );
  const one = { manifests: [key(records[0])], include_details: true };
  assert.equal((await search(a, one)).run_session_id, undefined);
  const link = db.prepare(
    "UPDATE local_workspace_links SET project_id=?,issue_id=? WHERE workspace_id=?",
  );
  link.run(blob(a), blob(group[0].id), blob(workspace));
  assert.equal((await search(a, one)).run_session_id, session);
  link.run(blob(b), blob(other.id), blob(workspace));
  db.prepare("UPDATE local_issues SET archived=1 WHERE id=?").run(
    blob(group[2].id),
  );
  await api("repos/" + repo + "/change-manifests/" + records[0].event_id);
  console.log("Project boundary, missing Issue and REST passed");
  mcp = spawn(path.join(path.dirname(binary), "lvk-mcp"), [], {
    env: {
      ...env,
      LVK_MCP_BACKEND_URL: base,
      VIBE_BACKEND_URL: base,
      LVK_MCP_TOKEN_FILE: path.join(instance, "data/access-internal.token"),
    },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const lines = createInterface({ input: mcp.stdout })[Symbol.asyncIterator]();
  let id = 0;
  const send = (msg) =>
    mcp.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...msg }) + "\n");
  async function rpc(method, params) {
    send({ id: ++id, method, params });
    for (;;) {
      const response = JSON.parse((await lines.next()).value);
      if (response.id !== id) continue;
      assert.ok(!response.error, JSON.stringify(response.error));
      return response.result;
    }
  }
  await rpc("initialize", {
    protocolVersion: "2025-03-26",
    capabilities: {},
    clientInfo: { name: "history", version: "1" },
  });
  send({ method: "notifications/initialized" });
  const name = "list_change_manifests";
  const tools = (await rpc("tools/list", {})).tools.map((t) => t.name);
  assert.ok(tools.includes(name) && !tools.includes("get_auto_merge_context"));
  async function list(args) {
    const r = await rpc("tools/call", { name, arguments: args });
    assert.ok(!r.isError, JSON.stringify(r).slice(0, 400));
    return JSON.parse(r.content[0].text);
  }
  assert.deepEqual(
    (await list({ project_id: b, workspace_id: workspace })).items,
    [],
  );
  const subset = await list({
    project_id: "HISTORY",
    run_ids: records.slice(1, 4).map((m) => m.event_id),
    issue_ids: group.slice(0, 2).map((i) => i.simple_id),
    include_details: true,
  });
  assert.deepEqual(subset.items.map(key), [records[1], records[3]].map(key));
  assert.ok(!JSON.stringify(subset).includes("session_id"));
  const pair = (m) => m.repository_id + "." + m.event_id;
  const fixed = (await list({ project_id: a })).items.map(pair).join(",");
  const newer = add(10, group[0].id, {
    created_at: "2026-12-10T16:05:00Z",
    base_commit: source,
    source_commit: later,
    changed_paths: ["other.txt"],
    goal: "Mention answer.txt " + source,
  });
  const large = Array.from({ length: 11 }, (_, i) =>
    add(11 + i, group[3].id, {
      changed_paths: ["large.txt"],
      summary: "x".repeat(4000),
      behavioral_changes: ["長い理由".repeat(3000)],
    }),
  );
  const filter = { issue_ids: [group[3].id] };
  const first = await list(filter);
  assert.ok(
    first.has_more && Buffer.byteLength(JSON.stringify(first.items)) <= 32768,
  );
  assert.deepEqual(
    [
      ...first.items,
      ...(await list({ ...filter, cursor: first.next_cursor })).items,
    ].map(key),
    large.map(key),
  );
  const big = await list({ ...filter, include_details: true });
  assert.equal(
    big.items[0].behavioral_changes[0],
    large[0].behavioral_changes[0],
  );
  assert.ok(big.has_more && big.items.length === 1);
  console.log("stdio discovery, details and summary byte pagination passed");
  const same = add(23, group[4].id, {
      changed_paths: [],
      source_commit: before,
    }),
    missing = add(24, group[4].id, {
      summary: "Unavailable commit",
      changed_paths: [],
      source_commit: "f".repeat(40),
    });
  assert.deepEqual(
    new Set((await search(a, { issues_only: true })).issue_ids),
    new Set(group.slice(0, 5).map((i) => i.id)),
  );
  const history = base + "/projects/" + a + "/change-history";
  browser = await chromium.launch({ args: ["--no-sandbox"] });
  page = await browser.newPage({ viewport: { width: 1440, height: 950 } });
  page.setDefaultTimeout(10000);
  page.on("pageerror", (error) => console.error(error.message));

  const button = (name) => page.getByRole("button", { name, exact: true });
  const rows = page
    .locator("button[aria-current]")
    .filter({ has: page.locator("time") });
  const content = page.locator("article");
  await page.goto(history.replace(a, b) + "?manifests=" + pair(records[0]));
  await expect(content).toContainText("No matching changes");
  await page.goto(history + "?manifests=" + fixed);
  await expect(rows).toHaveCount(7);
  await expect(rows.first()).toContainText(records[0].summary);
  await expect(content).toContainText("during shutdown");
  await capture("timeline");
  await button("Diff").click();
  await expect(
    content.getByText("recorded answer", { exact: false }).first(),
  ).toBeVisible();
  await expect(
    content.getByText("future answer", { exact: false }),
  ).toHaveCount(0);
  await capture("diff");
  const open = async (m) => {
    await page.goto(history + "?manifests=" + pair(m) + "&tab=diff");
    await expect(rows).toHaveCount(1);
  };
  await open(same);
  await expect(content).toContainText("No differences");
  await open(missing);
  await expect(content).toContainText("Cannot compare");
  await button("Side by side").click();
  await expect(content).toContainText("Cannot compare");
  await expect(content).toContainText("during shutdown");
  await button("Changes").click();
  await expect(content).toContainText("during shutdown");
  // The Git reader omits private paths without reporting them as exclusions.
  const hiddenCommit = await commit("# withheld content", ".gitignore");
  const hidden = add(30, group[7].id, {
    summary: "Hidden change",
    base_commit: later,
    source_commit: hiddenCommit,
    changed_paths: [".gitignore"],
  });
  const mixed = add(31, group[7].id, {
    base_commit: source,
    source_commit: hiddenCommit,
    changed_paths: ["other.txt", ".gitignore"],
  });
  await open(hidden);
  await expect(content).toContainText("None of the recorded files");
  await expect(content).not.toContainText("No differences");
  await capture("hidden");
  await open(mixed);
  await expect(content).toContainText("Partial diff");
  await expect(
    content.getByText("future answer", { exact: false }).first(),
  ).toBeVisible();
  await expect(content).not.toContainText("withheld content");
  await capture("mixed");
  console.log("Fixed, empty, unavailable and restricted Diff passed");
  const ids = group.map((i) => i.id);
  await page.goto(history + "?issues=" + ids.slice(0, 3).join(","));
  await expect(rows).toHaveCount(8);
  await expect(rows.first()).toContainText(newer.summary);
  await page.goto(
    history +
      "?issues=" +
      ids.slice(0, 3).join(",") +
      "&keywords=" +
      encodeURIComponent(JSON.stringify(["retries", "logs"])) +
      "&operator=or",
  );
  await expect(rows).toHaveCount(5);
  await page.goto(
    history + "?commit_sha=" + source.slice(0, 10) + "&changed_path=answer.txt",
  );
  await expect(rows).toHaveCount(7);
  await page.goto(
    base +
      "/projects/" +
      a +
      "/graph?issues=" +
      ids.join(",") +
      "&issue=" +
      ids[0],
  );
  const graph = page.getByLabel("Issue graph", { exact: true });
  const camera = () =>
    graph.locator(".react-flow__viewport").evaluate((el) => el.style.transform);
  await expect(graph).toBeVisible();
  await expect(page.locator("[data-graph-opening]")).toHaveCount(0);
  const initial = await camera();
  await graph.focus();
  await graph.press("=");
  await expect.poll(camera).not.toBe(initial);
  await graph.press("ArrowRight");
  const manual = await camera();
  await capture("graph");
  await button("View history for 20 selected issues").click();
  await expect(rows.first()).toBeVisible();
  assert.deepEqual(
    new Set(new URL(page.url()).searchParams.get("issues").split(",")),
    new Set(ids),
  );
  const keyword = page.getByRole("searchbox", { name: "Search", exact: true });
  await keyword.fill("shutdown retries");
  await keyword.press("Enter");
  await expect(rows).toHaveCount(3);
  await rows.nth(1).click();
  await button("Diff").click();
  await expect(content).toContainText(records[3].summary);
  await button("Graph").click();
  await expect(graph).toBeVisible();
  await expect(page.locator("[data-graph-opening]")).toHaveCount(0);
  assert.equal(await camera(), manual);
  assert.equal(new URL(page.url()).searchParams.get("issue"), ids[0]);
  assert.equal(new URL(page.url()).searchParams.get("issues"), ids.join(","));
  await button("Change History").click();
  await expect(keyword).toHaveValue("shutdown retries");
  await expect(content).toContainText(records[3].summary);
  await expect(button("Diff")).toHaveAttribute("aria-pressed", "true");
  await button("Show results in graph").click();
  await expect(graph).toBeVisible();
  assert.equal(new URL(page.url()).searchParams.get("issues"), ids[0]);
  await button("Change History").click();
  await content.getByText(group[0].simple_id).click();
  await button("View change history for this issue").click();
  await expect(rows).toHaveCount(4);
  assert.deepEqual(
    await rows.locator("span.line-clamp-3").allTextContents(),
    [newer, records[0], records[3], records[6]].map((m) => m.summary),
  );
  console.log("Graph state, explicit transfer, Issue panel passed");
  // Use unquoted MCP link parameters that JSON parsing could silently coerce.
  for (const prefix of ["1e23456", "100"])
    add(40, group[8].id, {
      source_commit: prefix.padEnd(40, "a"),
      summary: "SHA " + prefix,
      changed_paths: ["1e3"],
    });
  for (const prefix of ["1e2", "1e23456"]) {
    const query = {
      commit_sha: prefix,
      changed_path: "1e3",
      issue_ids: [ids[8]],
    };
    const found = await list(query);
    assert.deepEqual(
      found.items.map((item) => item.summary),
      ["SHA 1e23456"],
    );
    await page.goto(
      history +
        "?issues=" +
        ids[8] +
        "&commit_sha=" +
        prefix +
        "&changed_path=1e3",
    );
    await expect(content).toContainText(found.items[0].summary);
    await button("Search").click();
    await expect(rows).toHaveCount(1);
    await expect(content).toContainText(found.items[0].summary);
    assert.equal(new URL(page.url()).searchParams.get("commit_sha"), prefix);
  }
  await capture("literal");
  const many = Array.from({ length: 34 }, (_, i) =>
    add(60 + i, ids[9], { summary: "Reading " + i }),
  );
  await page.goto(history + "?issues=" + ids[9]);
  await expect(content).toContainText(many[0].summary);
  await button("Graph").click();
  await expect(graph).toBeVisible();
  add(59, ids[9], { summary: "Newer record" });
  await button("Change History").click();
  await expect(rows.first()).toContainText("Newer record");
  await expect(rows.nth(1)).toHaveAttribute("aria-current", "true");
  await expect(content).toContainText(many[0].summary);
  await button("Load more").click();
  await rows.nth(26).click();
  await button("Diff").click();
  await button("Graph").click();
  await expect(graph).toBeVisible();
  await button("Change History").click();
  await expect(rows).toHaveCount(35);
  await expect(rows.nth(26)).toHaveAttribute("aria-current", "true");
  await expect(rows.nth(26)).toBeInViewport();
  await expect(content).toContainText(many[25].summary);
  await expect(button("Diff")).toHaveAttribute("aria-pressed", "true");
  await expect(
    content.getByText("recorded answer", { exact: false }).first(),
  ).toBeVisible();
  await capture("restored");
  await rows.nth(27).click();
  await expect(content).toContainText(many[26].summary);

  await page.goto(
    base + "/projects/" + a + "/graph?issues=" + ids.slice(0, 3).join(","),
  );
  await button("Whole graph").click();
  await page.getByPlaceholder("Search issues...").fill(group[19].title);
  await expect(page.getByText(/1 shown \/ 20 issues/)).toBeVisible();
  await capture("selection");
  await button("View history for 3 selected issues").click();
  await expect(rows).toHaveCount(8);
  assert.equal(
    new URL(page.url()).searchParams.get("issues"),
    ids.slice(0, 3).join(","),
  );
  await expect(button("Changes")).toHaveAttribute("aria-pressed", "true");
  console.log("Literal links, auto and paged selections, graph scope passed");

  // Overflow both columns with a real Git patch and matching Manifest.
  const dates = Array.from({ length: 90 }, (_, i) =>
    new Date(Date.UTC(2026, 0, i + 1)).toISOString().slice(0, 10),
  );
  const calendar = await commit(dates.join("\n"), "dates.txt");
  const long = add(100, ids[10], {
    base_commit: hiddenCommit,
    source_commit: calendar,
    changed_paths: ["dates.txt"],
    summary:
      "Record daily snapshots for every day of the first quarter to verify the reporting calendar across month boundaries",
    goal: "Verify daily coverage.",
    behavioral_changes: dates.map((day) => "Include snapshot for " + day),
  });
  await mkdir(path.join(dir, "openwiki"));
  await commit("# Calendar documentation", "openwiki/index.md");
  await api(
    "repos/" + repo + "/documentation",
    {
      documentation_mode: "openwiki",
      target_branch: "main",
      output_language: "en",
    },
    "PUT",
  );
  await page.setViewportSize({ width: 1920, height: 950 });
  const pairFilter = [long, newer].map(pair).join(",");
  await page.goto(history + "?manifests=" + pairFilter);
  await button("Hide Right Sidebar").click();
  await keyword.fill("verify mention");
  await page.locator("[name=operator]").selectOption("or");
  await button("Search").click();
  await expect(rows).toHaveCount(2);
  await rows.last().click();
  const title = content.locator("h2");
  await expect(title).toHaveText(long.summary);
  await page.evaluate(() => document.fonts.ready);
  const [widthRem, gap] = await keyword.evaluate((el) => {
    const box = el.parentElement.getBoundingClientRect();
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
    return [
      box.width / rem,
      el.parentElement.nextElementSibling.getBoundingClientRect().left -
        box.right,
    ];
  });
  expect(widthRem).toBeCloseTo(48);
  expect(gap).toBeLessThan(24);
  const titleLines = () =>
    title.evaluate((el) =>
      Math.round(el.offsetHeight / parseFloat(getComputedStyle(el).lineHeight)),
    );
  expect(await titleLines()).toBe(1);
  const bodyWidth = await content.getByText(long.goal).evaluate((goal) => {
    const body = goal.closest("section").parentElement;
    const probe = document.createElement("div");
    probe.style.width = "76ch";
    body.append(probe);
    const difference = body.offsetWidth - probe.offsetWidth;
    probe.remove();
    return difference;
  });
  expect(bodyWidth).toBe(0);
  for (const tab of ["Diff", "Changes", "Side by side"]) {
    await button(tab).click();
    await expect(button(tab)).toHaveAttribute("aria-pressed", "true");
    await expect(keyword).toHaveValue("verify mention");
    await expect(rows.last()).toHaveAttribute("aria-current", "true");
    const params = new URL(page.url()).searchParams;
    expect(params.get("manifests")).toBe(pairFilter);
    expect(params.get("operator")).toBe("or");
    expect(params.get("selected")).toBe(pair(long));
  }
  await button("Graph").click();
  await expect(graph).toBeVisible();
  await button("Change History").click();
  await expect(button("Side by side")).toHaveAttribute("aria-pressed", "true");
  await page.reload();
  const left = content.getByRole("region", { name: "Changes" });
  const right = content.getByRole("region", { name: "Diff" });
  await expect(
    right.getByText("2026-01-01", { exact: false }).first(),
  ).toBeVisible();
  await expect(left).toContainText(long.goal);
  expect((await left.boundingBox()).x).toBeLessThan(
    (await right.boundingBox()).x,
  );
  const top = (pane) => pane.evaluate((el) => el.scrollTop);
  const listPane = page.getByRole("region", { name: "Change History" });
  const listTop = await top(listPane);
  const headerY = (await title.boundingBox()).y;
  for (const [pane, other] of [
    [left, right],
    [right, left],
  ]) {
    expect(await pane.evaluate((el) => el.scrollHeight > el.clientHeight)).toBe(
      true,
    );
    const otherTop = await top(other);
    await pane.hover();
    await page.mouse.wheel(0, 320);
    await expect.poll(() => top(pane)).toBeGreaterThan(0);
    expect(await top(other)).toBe(otherTop);
    expect(await top(listPane)).toBe(listTop);
    expect((await title.boundingBox()).y).toBe(headerY);
  }

  // The Project utility pane must keep its own selection and resize behavior.
  await button("Open Wiki").click();
  await button("index").click();
  const wiki = page.getByRole("region", { name: "Wiki article" });
  await expect(wiki).toContainText("Calendar documentation");
  const separator = page.locator("#kanban-separator");
  const grip = await separator.boundingBox();
  await page.mouse.move(grip.x + grip.width / 2, grip.y + grip.height / 2);
  await page.mouse.down();
  await page.mouse.move(grip.x - 100, grip.y + grip.height / 2, { steps: 8 });
  await page.mouse.up();
  await expect
    .poll(async () => (await separator.boundingBox()).x)
    .toBeLessThan(grip.x - 50);
  await rows.first().click();
  await expect(right).toContainText("other.txt");
  await expect(wiki).toContainText("Calendar documentation");
  await rows.last().click();
  await expect(right).toContainText("dates.txt");
  await page.locator('[data-workspace-file-path="answer.txt"]').click();
  const closePreview = button("Close preview");
  await expect(closePreview).toBeVisible();
  await page.setViewportSize({ width: 1024, height: 850 });
  await button("Hide Right Sidebar").click();
  await expect.poll(titleLines).toBeGreaterThan(1);
  await rows.first().click();
  await expect(title).toHaveText(newer.summary);
  await expect(left).toContainText(newer.goal);
  await expect(
    right.getByText("future answer", { exact: false }).first(),
  ).toBeVisible();
  await expect(right).toContainText("other.txt");
  await expect(right).not.toContainText("dates.txt");
  expect(await top(left)).toBe(0);
  expect(await top(right)).toBe(0);
  await expect(button("Side by side")).toHaveAttribute("aria-pressed", "true");
  await expect(
    page.locator('[data-workspace-file-path="answer.txt"]'),
  ).toHaveAttribute("aria-current", "true");
  await capture("split-preview");
  await closePreview.click();
  await expect(left).toContainText(newer.goal);
  await expect(right).toContainText("other.txt");
  await page.setViewportSize({ width: 1440, height: 950 });
  console.log("Layout, split scrolling, selection and file preview passed");
  await configure("JA", "DARK");
  await page.goto(history + "?issues=" + ids.slice(0, 3).join(","));
  await button("右サイドバーを隠す").click();
  await rows.nth(1).click();
  await button("並べて表示").click();
  await expect(
    content.getByText("recorded answer", { exact: false }).first(),
  ).toBeVisible();
  await capture("split");
  await button("絞り込み").click();
  await capture("filters");
  await page.setViewportSize({ width: 390, height: 840 });
  await page.goto(history + "?manifests=" + pair(newer));
  await expect(content).toContainText(newer.summary);
  // The Project utility sidebar is an overlay on narrow screens.
  const hide = button("右サイドバーを隠す");
  if (await hide.isVisible()) await hide.click();
  await expect(button("変更内容")).toBeVisible();
  await capture("mobile");
  await button("一覧へ戻る").click();
  await expect(rows).toHaveCount(1);
  await capture("mobile-list");
  await page.goto(history + "?issues=" + ids.slice(0, 3).join(","));
  await expect(button("絞り込み")).toBeVisible();
  if (await hide.isVisible()) await hide.click();
  await button("絞り込み").click();
  await page.locator("[name=changed_path]").fill("other.txt");
  await button("検索").click();
  await rows.first().click();
  for (const tab of ["Diff", "変更内容", "並べて表示"]) {
    await button(tab).click();
    await expect(button(tab)).toHaveAttribute("aria-pressed", "true");
  }
  await expect(
    content.getByText("future answer", { exact: false }).first(),
  ).toBeVisible();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await capture("mobile-split");
  await button("一覧へ戻る").click();
  await rows.first().click();
  await expect(button("並べて表示")).toHaveAttribute("aria-pressed", "true");
  await button("一覧へ戻る").click();
  await button("検索結果をグラフで表示").click();
  await expect(page).toHaveURL(/\/graph\?/);
  console.log("Japanese mobile direct link passed");
} catch (e) {
  await capture("failure");
  if (page)
    console.error((await page.locator("body").innerText()).slice(0, 500));
  throw e;
} finally {
  await browser?.close();
  mcp?.kill();
  db?.close();
  server.kill();
  if (server.exitCode === null && server.signalCode === null)
    await once(server, "exit");
  await rm(sandbox, { recursive: true, force: true });
}
