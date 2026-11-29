// Real HTTP and browser integration on a disposable database. The
// source DB connection is read-only and only graph fixture rows are copied.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { chromium, expect } from "@playwright/test";

import { DatabaseSync, backup } from "node:sqlite";
import { verifyGraphFixedStatuses } from "./graph-fixed-statuses.mjs";
import { measureGraphPan } from "./graph-pan.mjs";
import { seedGraphFixture } from "./graph-fixture.mjs";
import { isolatedEnvironment } from "../server/fixtures/issue-comments-env.mjs";

const root = process.cwd();
const [binary, source, project, output] = process.argv.slice(2);
assert.ok(
  binary && source && project && output,
  "Usage: node tests/kanban/graph.mjs SERVER GRAPH_SOURCE_DB PROJECT_ID OUTPUT",
);
const artifacts = resolve(output);
await mkdir(artifacts, { recursive: true, mode: 0o700 });
const instance = await mkdtemp(resolve(artifacts, "kanban-graph-fixture-"));
const env = isolatedEnvironment(process.env, instance, root);
const fixtureBin = resolve(instance, "bin");
await mkdir(fixtureBin);
for (const executable of ["codex", "claude"])
  await writeFile(resolve(fixtureBin, executable), "#!/bin/sh\nexit 1\n", {
    mode: 0o755,
  });
env.PATH = `${fixtureBin}:${env.PATH}`;
const server = spawn(resolve(binary), [], {
  cwd: root,
  env,
  stdio: ["ignore", "pipe", "pipe"],
});
let logs = "";
for (const stream of [server.stdout, server.stderr]) {
  stream.on("data", (buffer) => {
    logs = (logs + buffer).slice(-12000);
  });
}

let browser;
let base;
const json = (data) => JSON.stringify(data);
let counts = (shown, total, indexed, unplaced) =>
  `${shown} shown / ${total} issues · ${indexed} indexed · ${total - indexed} unindexed · ${unplaced} unplaced`;
async function api(path, method = "GET", body) {
  const response = await fetch(base + path, {
    method,
    headers: { "content-type": "application/json", "x-lvk-csrf": "local" },
    body: body === undefined ? undefined : json(body),
    redirect: "error",
  });
  assert.ok(
    response.ok,
    `${method} ${path}: ${response.status} ${await response.clone().text()}`,
  );
  const result = await response.json();
  assert.notEqual(result.success, false, result.message);
  return result.data ?? result;
}

function vectorDistance(left, right) {
  const a = Buffer.from(left, "base64");
  const b = Buffer.from(right, "base64");
  let product = 0;
  for (let offset = 0; offset < a.length; offset += 4)
    product += a.readFloatLE(offset) * b.readFloatLE(offset);
  return Math.max(0, Math.min(2, 1 - product));
}

function quantiles(numbers) {
  const values = numbers.toSorted((a, b) => a - b);
  return Object.fromEntries(
    [0, 0.25, 0.5, 0.75, 1].map((q) => [
      q,
      values[Math.floor((values.length - 1) * q)]?.toFixed(4) ?? null,
    ]),
  );
}

run: try {
  for (let i = 0; i < 120; i++) {
    assert.equal(server.exitCode, null, logs);
    try {
      const ports = JSON.parse(
        await readFile(resolve(instance, "ports/vibe-kanban.port")),
      );
      const origin = `http://127.0.0.1:${ports.main_port}`;
      if ((await fetch(origin + "/api/info")).ok) {
        base = origin;
        break;
      }
    } catch {}
    await sleep(250);
  }
  assert.ok(base, logs);
  const fixture = seedGraphFixture(
    source,
    resolve(instance, "data/db.v2.sqlite"),
    project,
  );
  if (process.env.LVK_GRAPH_FREEZE_SOURCE) {
    const db = new DatabaseSync(resolve(instance, "data/db.v2.sqlite"), {
      readOnly: true,
    });
    try {
      await backup(db, process.env.LVK_GRAPH_FREEZE_SOURCE);
    } finally {
      db.close();
    }
  }
  const { total, recorded, registered } = fixture;
  assert.ok(total > 0 && registered > 3);

  const info = await api("/api/info");
  const config = {
    ...info.config,
    language: "EN",
    theme: "DARK",
    disclaimer_acknowledged: true,
    onboarding_acknowledged: true,
    remote_onboarding_acknowledged: true,
    telemetry_acknowledged: true,
    analytics_enabled: false,
    showcases: { seen_features: ["workspaces-guide"] },
  };
  await api("/api/config", "PUT", config);
  const issueList = await api(
    `/api/local/v1/fallback/issues?project_id=${project}&scope=all`,
  );
  const titleById = new Map(issueList.issues.map((issue) => [issue.id, issue]));
  assert.equal(titleById.size, total);
  const retainedIssue = issueList.issues.find(
    ({ id, archived }) => archived && id,
  );
  assert.ok(retainedIssue);
  const otherProjectName = "Graph board fixture";
  const otherProject = await api("/api/local/v1/projects", "POST", {
    key: "GRAPHQA",
    organization_id: "00000000-0000-0000-0000-000000000002",
    name: otherProjectName,
    color: "210 60% 45%",
  });
  const otherStatuses = (
    await api(
      `/api/local/v1/fallback/project_statuses?project_id=${otherProject.id}`,
    )
  ).project_statuses.filter(({ hidden }) => !hidden);
  const createBoardIssue = (title, status, rank) =>
    api("/api/local/v1/issues", "POST", {
      project_id: otherProject.id,
      status_id: status.id,
      title,
      sort_order: rank,
      extension_metadata: null,
    });
  const movableIssue = await createBoardIssue(
    "Move this card",
    otherStatuses[0],
    1024,
  );
  await createBoardIssue("Drop next to this card", otherStatuses[1], 2048);
  const saved = await api(`/api/projects/${project}/saved-filters`, "POST", {
    request_id: crypto.randomUUID(),
    definition: {
      name: "Graph archive fixture",
      natural_language: null,
      context: null,
      machine: {
        simple_id: retainedIssue.simple_id,
        status_ids: [],
        priorities: [],
        assignee_ids: [],
        tag_ids: [],
        tag_mode: "any",
        include_unassigned: false,
        archived: "all",
        search: null,
        created_at: null,
        updated_at: null,
        relation: null,
      },
    },
  });
  const url = `/api/projects/${project}/kanban-graph`;
  const start = performance.now();
  const fullResponse = await fetch(base + url + "?include_vectors=true");
  assert.equal(fullResponse.headers.get("cache-control"), "no-store");
  const bytes = await fullResponse.text();
  const apiMs = performance.now() - start;
  assert.equal(fullResponse.status, 200, bytes.slice(0, 400));
  const snapshot = JSON.parse(bytes).data;
  const indexed = snapshot.valid_vector_count ?? snapshot.indexed_count;
  if (snapshot.registered_issue_count !== undefined) {
    counts = (shown, total) => `${shown} shown / ${total} issues`;
    assert.equal(snapshot.registered_issue_count, registered);
    assert.equal(snapshot.registered_chunk_count, fixture.chunks);
  }
  assert.equal(snapshot.issue_ids.length, total);
  assert.equal(snapshot.input.relationships.length, recorded);
  const lightStart = performance.now();
  const lightResponse = await fetch(base + url);
  const lightBytes = await lightResponse.text();
  const statusMs = performance.now() - lightStart;
  assert.equal(lightResponse.status, 200);
  const light = JSON.parse(lightBytes).data;
  assert.equal(light.input, undefined);
  if (light.registered_issue_count !== undefined) {
    assert.equal(light.registered_issue_count, registered);
    assert.equal(light.registered_chunk_count, fixture.chunks);
    assert.equal(light.valid_vector_count, undefined);
  }
  assert.equal(indexed, registered);
  const vectorById = snapshot.input.vectors;
  const known = snapshot.input.relationships.flatMap(({ source, target }) =>
    vectorById[source] && vectorById[target]
      ? [vectorDistance(vectorById[source], vectorById[target])]
      : [],
  );

  browser = await chromium.launch({ headless: true, args: ["--no-sandbox"] });
  const page = await browser.newPage({
    viewport: { width: 1440, height: 960 },
  });
  page.setDefaultTimeout(20000);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const NativeWorker = window.Worker;
    window.graphRuns = [];
    window.Worker = class extends NativeWorker {
      postMessage(message, options) {
        if (message.mode && message.input?.vectors) {
          const start = performance.now();
          this.addEventListener(
            "message",
            ({ data }) => {
              if (data.layout)
                window.graphRuns.push({
                  mode: message.mode,
                  elapsed: performance.now() - start,
                  layout: data.layout,
                });
            },
            { once: true },
          );
        }
        return super.postMessage(message, options);
      }
    };
  });
  await page.goto(base + `/projects/${project}`);
  const graphTab = page.getByRole("button", {
    name: "Kanban Graph",
    exact: true,
  });
  await graphTab.click();
  await expect(
    page.getByText(counts(indexed, total, indexed, total - indexed)),
  ).toBeVisible({ timeout: 30000 });
  const viewport = page.locator(".react-flow__viewport");
  const renderedNodes = page.locator(".react-flow__node");
  const renderedEdges = page.locator(".react-flow__edge");
  await expect(renderedNodes.first()).toBeVisible();
  assert.deepEqual(
    await page.locator(".react-flow").evaluate((root) => {
      const theme = (element) =>
        getComputedStyle(element).getPropertyValue("--bg-primary").trim();
      return [theme(root), theme(document.documentElement)];
    }),
    await page.evaluate(() => {
      const theme = getComputedStyle(document.documentElement)
        .getPropertyValue("--bg-primary")
        .trim();
      return [theme, theme];
    }),
  );
  const fit = page.getByRole("button", { name: "Fit all visible issues" });
  await fit.click();
  await page.screenshot({
    path: resolve(artifacts, "semantic-desktop-dark.png"),
  });
  const initial = await viewport.evaluate((el) => el.style.transform);
  await page.getByRole("button", { name: "Zoom in" }).click();
  await expect
    .poll(() => viewport.evaluate((el) => el.style.transform))
    .not.toBe(initial);
  const graph = page.getByLabel("Issue graph", { exact: true });
  await graph.focus();
  const zoomed = await viewport.evaluate((el) => el.style.transform);
  await page.keyboard.press("ArrowRight");
  await expect
    .poll(() => viewport.evaluate((el) => el.style.transform))
    .not.toBe(zoomed);
  await page.keyboard.press("Home");

  const semantic = await page.evaluate(() => window.graphRuns[0]);
  const semanticIds = new Set(semantic.layout.nodes.map(({ id }) => id));
  assert.deepEqual(semanticIds, new Set(Object.keys(vectorById)));
  const search = page.getByPlaceholder("Search issues...");
  const numberAndTitle = renderedNodes.first().locator("button");
  const label = await numberAndTitle.getAttribute("title");
  const issueNumber = label.split(" ")[0];
  const shownFromServer = titleById.get(
    await renderedNodes.first().getAttribute("data-id"),
  );
  assert.ok(label.includes(shownFromServer.title));
  const initialPositions = new Map(
    await renderedNodes.evaluateAll((nodes) =>
      nodes.map((node) => [node.dataset.id, node.style.transform]),
    ),
  );
  const checkbox = page.getByRole("checkbox", {
    name: "Include related issues",
  });
  await checkbox.uncheck();
  await search.fill(issueNumber);
  await expect(renderedNodes).toHaveCount(1);
  const chosen = renderedNodes.first();
  const chosenId = await chosen.getAttribute("data-id");
  assert.equal(
    await chosen.evaluate((node) => node.style.transform),
    initialPositions.get(chosenId),
  );
  await chosen.locator("button").click();
  await expect(page).toHaveURL(new RegExp(`/issues/${chosenId}`));
  await page.goBack();
  await expect(search).toBeVisible();
  await search.clear();
  await expect(
    page.getByText(counts(indexed, total, indexed, total - indexed)),
  ).toBeVisible();
  assert.equal(await page.evaluate(() => window.graphRuns.length), 1);

  const savedSelect = page.getByRole("combobox", { name: "Saved filter" });
  if (!process.env.LVK_GRAPH_PAN_ONLY) {
    await fit.click();
    const excluded = renderedNodes
      .locator(`[title^="${issueNumber} "]`)
      .first();
    const other =
      issueNumber === retainedIssue.simple_id
        ? renderedNodes
            .locator(`button:not([title^="${retainedIssue.simple_id} "])`)
            .first()
        : excluded;
    const detailId = await other.locator("..").getAttribute("data-id");
    const savedPosition = initialPositions.get(retainedIssue.id);
    await other.click();
    await expect(page).toHaveURL(new RegExp(`/issues/${detailId}`));
    const closeDetail = page.getByRole("button", {
      name: "Close panel",
      exact: true,
    });
    await expect(closeDetail).toBeVisible();
    let releaseEvaluation;
    const evaluationGate = new Promise((resolve) => {
      releaseEvaluation = resolve;
    });
    const evaluationUrl = "**/saved-filters/*/evaluate";
    let evaluationStarted = false;
    await page.route(evaluationUrl, async (route) => {
      evaluationStarted = true;
      await evaluationGate;
      await route.continue().catch(() => {});
    });
    try {
      await savedSelect.selectOption(saved.id);
      await expect.poll(() => evaluationStarted).toBe(true);
      await expect(page).toHaveURL(new RegExp(`/issues/${detailId}`));
    } finally {
      releaseEvaluation();
    }
    await expect
      .poll(() => new URL(page.url()).pathname)
      .toBe(`/projects/${project}`);
    assert.equal(new URL(page.url()).searchParams.get("savedFilter"), saved.id);
    await expect(closeDetail).toHaveCount(0);
    await expect(
      renderedNodes.locator(`[title^="${titleById.get(detailId).simple_id} "]`),
    ).toHaveCount(0);
    await page.unroute(evaluationUrl);
    await fit.click();
    const kept = renderedNodes.locator(
      `button[title^="${retainedIssue.simple_id} "]`,
    );
    await expect(kept).toBeVisible();
    await expect
      .poll(() => kept.locator("..").evaluate((node) => node.style.transform))
      .toBe(savedPosition);
    assert.equal(await page.evaluate(() => window.graphRuns.length), 1);
    await savedSelect.selectOption("__none__");
    await fit.click();
  }

  await savedSelect.selectOption(saved.id);
  await expect(
    page.getByText(counts(1, total, indexed, total - indexed)),
  ).toBeVisible();
  await fit.click();
  await expect(renderedNodes).toHaveCount(1);
  await expect(renderedNodes.first()).toHaveAttribute(
    "data-id",
    retainedIssue.id,
  );
  await savedSelect.selectOption("__none__");
  await expect(
    page.getByText(counts(indexed, total, indexed, total - indexed)),
  ).toBeVisible();
  assert.equal(await page.evaluate(() => window.graphRuns.length), 1);

  const lineageButton = page.getByRole("button", {
    name: "Lineage",
    exact: true,
  });
  await lineageButton.click();
  await expect(page.getByText(counts(total, total, indexed, 0))).toBeVisible({
    timeout: 30000,
  });
  await expect(renderedEdges.first()).toBeAttached();
  await fit.click();
  const lineage = await page.evaluate(() =>
    window.graphRuns.find(({ mode }) => mode === "lineage"),
  );
  const exampleEdge = lineage.layout.edges.find(
    ({ kind, origins }) =>
      kind !== "similarity" &&
      origins?.some(({ source, target }) =>
        /runner|sqlite/i.test(
          titleById.get(source).title + titleById.get(target).title,
        ),
      ),
  );
  if (exampleEdge) {
    const { kind, source, target } = exampleEdge;
    const edge = page.locator(
      `.react-flow__edge[data-id="${kind}:${source}:${target}"]`,
    );
    await edge.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByText("Recorded on", { exact: true })).toBeVisible();
    await page.screenshot({
      path: resolve(artifacts, "lineage-recorded-relationship.png"),
    });
    await page.getByRole("button", { name: "Close", exact: true }).click();
  }
  if (snapshot.registered_issue_count !== undefined) {
    const hit = await page
      .locator(".graph-relationship-hit")
      .evaluateAll((paths) => {
        for (const path of paths) {
          const point = path
            .getPointAtLength(path.getTotalLength() / 2)
            .matrixTransform(path.getScreenCTM());
          if (document.elementFromPoint(point.x, point.y) === path)
            return {
              x: point.x,
              y: point.y,
              label: path.parentElement.getAttribute("aria-label"),
            };
        }
      });
    assert.ok(hit, "Expected a relationship that can be selected by pointer");
    await page.mouse.click(hit.x, hit.y);
    await expect(
      page.getByRole("button", { name: hit.label, exact: true }),
    ).toHaveAttribute("aria-pressed", "true");
    await page.getByRole("button", { name: "Close", exact: true }).click();
  }
  const candidates = lineage.layout.edges.filter(
    ({ kind }) => kind === "similarity",
  );
  const explicit = lineage.layout.edges.length - candidates.length;
  const range = page.getByRole("slider");
  const defaultThreshold = Number(await range.inputValue());
  if (process.env.LVK_GRAPH_PAN_ONLY) {
    const sourceSha = execFileSync("git", ["rev-parse", "HEAD"], {
      encoding: "utf8",
    }).trim();
    const measure = async (name, value) => {
      await range.fill(String(value));
      await expect(range).toHaveValue(String(value));
      const inferred = candidates.filter(
        ({ distance }) => distance <= value,
      ).length;
      const result = await measureGraphPan(page, fit, name, {
        total: explicit + inferred,
        inferred,
      });
      if (result.profile) {
        await writeFile(
          resolve(artifacts, `${name}.cpuprofile`),
          JSON.stringify(result.profile),
        );
        delete result.profile;
      }
      return result;
    };
    const result = {
      sourceSha,
      build: info.build_info,
      fixture,
      nodes: lineage.layout.nodes.length,
      defaultThreshold,
      defaultPan: await measure("default", defaultThreshold),
      maximumPan: await measure("maximum", 2),
    };
    await writeFile(
      resolve(artifacts, "pan.json"),
      JSON.stringify(result, null, 2),
    );
    console.log(JSON.stringify(result, null, 2));
    break run;
  }

  await page.screenshot({
    path: resolve(artifacts, "lineage-desktop-dark.png"),
  });
  const runnerIssues = issueList.issues.filter(({ title }) =>
    /runner/i.test(title),
  );
  const runnerIds = new Set(runnerIssues.map(({ id }) => id));
  const runnerRecorded = lineage.layout.edges.filter(
    ({ source, target, kind }) =>
      kind !== "similarity" && (runnerIds.has(source) || runnerIds.has(target)),
  );
  if (runnerIssues.length > 0) {
    await search.fill("Runner");
    await expect(
      page.getByText(counts(runnerIssues.length, total, indexed, 0)),
    ).toBeVisible();
    await fit.click();
    for (const { id } of runnerIssues)
      await expect(
        renderedNodes.filter({
          has: page.locator(`button[title^="${titleById.get(id).simple_id} "]`),
        }),
      ).toBeVisible();
    await page.screenshot({
      path: resolve(artifacts, "lineage-runner-filter.png"),
    });
    await search.clear();
    await expect(
      page.getByText(counts(total, total, indexed, 0)),
    ).toBeVisible();
    await fit.click();
  }
  const lineageTransform = await viewport.evaluate((el) => el.style.transform);
  await range.focus();
  await page.keyboard.press("Home");
  await expect(range).toHaveValue("0");
  await expect(page.locator(".react-flow__edge.graph-similarity")).toHaveCount(
    candidates.filter(({ distance }) => distance === 0).length,
  );
  await page.keyboard.press("End");
  await expect(range).toHaveValue("2");
  await expect(
    page.locator(".react-flow__edge.graph-similarity").first(),
  ).toBeAttached();
  assert.equal(
    await viewport.evaluate((el) => el.style.transform),
    lineageTransform,
  );
  assert.equal(await page.evaluate(() => window.graphRuns.length), 2);

  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Performance.enable");
  const maximumThresholdFrames = await measureGraphPan(page, fit, "maximum", {
    total: explicit + candidates.length,
    inferred: candidates.length,
  });
  await range.fill(String(defaultThreshold));
  const defaultInferred = candidates.filter(
    ({ distance }) => distance <= defaultThreshold,
  ).length;
  const defaultThresholdFrames = await measureGraphPan(page, fit, "default", {
    total: explicit + defaultInferred,
    inferred: defaultInferred,
  });
  const zoomIn = page.getByRole("button", { name: "Zoom in", exact: true });
  for (let i = 0; i < 8; i++) await zoomIn.click();
  const zoomedNodeCount = await renderedNodes.count();
  assert.ok(zoomedNodeCount > 0 && zoomedNodeCount < total);
  const heap = (await cdp.send("Performance.getMetrics")).metrics.find(
    ({ name }) => name === "JSHeapUsedSize",
  )?.value;
  await page.getByRole("button", { name: "Semantic Map", exact: true }).click();
  await expect(
    page.getByText(counts(indexed, total, indexed, total - indexed)),
  ).toBeVisible();
  await lineageButton.click();
  await expect(page.getByText(counts(total, total, indexed, 0))).toBeVisible();
  assert.equal(await page.evaluate(() => window.graphRuns.length), 2);

  const injectFailure = (route) =>
    route.fulfill({
      status: 503,
      json: { success: false, message: "Isolated failure" },
    });
  const inputUrl = "**/kanban-graph?include_vectors=true";
  await page.route(inputUrl, injectFailure);
  await page.getByRole("button", { name: "Regenerate", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Retry", exact: true }),
  ).toBeEnabled();
  await expect(renderedNodes.first()).toBeVisible();
  await page.unroute(inputUrl, injectFailure);
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect.poll(() => page.evaluate(() => window.graphRuns.length)).toBe(3);
  await expect(
    page.getByRole("button", { name: "Regenerate", exact: true }),
  ).toBeEnabled();
  const repeated = await page.evaluate(() => window.graphRuns.at(-1).layout);
  assert.deepEqual(repeated, lineage.layout);

  const semanticButton = page.getByRole("button", {
    name: "Semantic Map",
    exact: true,
  });
  await semanticButton.click();
  await page.getByRole("button", { name: "Regenerate", exact: true }).click();
  await expect.poll(() => page.evaluate(() => window.graphRuns.length)).toBe(4);
  await expect(
    page.getByRole("button", { name: "Regenerate", exact: true }),
  ).toBeEnabled();
  assert.deepEqual(
    await page.evaluate(() => window.graphRuns.at(-1).layout),
    semantic.layout,
  );

  const graphStatus = "**/kanban-graph";
  const reportIndexing = async (route) => {
    const response = await route.fetch();
    const payload = await response.json();
    payload.data.index_state = "indexing";
    await route.fulfill({ response, json: payload });
  };
  await page.route(graphStatus, reportIndexing);
  await page.getByRole("button", { name: "Kanban board", exact: true }).click();
  await graphTab.click();
  await expect(
    page.getByText("The embedding index is being prepared.", { exact: false }),
  ).toBeVisible();
  await expect(renderedNodes.first()).toBeVisible();
  await page.unroute(graphStatus, reportIndexing);

  const denyAccess = (route) =>
    route.fulfill({ status: 403, json: { success: false } });
  await page.route(graphStatus, denyAccess);
  await page.getByRole("button", { name: "Kanban board", exact: true }).click();
  await graphTab.click();
  await expect(
    page.getByRole("button", { name: "Retry", exact: true }),
  ).toBeEnabled();
  await expect(renderedNodes).toHaveCount(0);
  await page.unroute(graphStatus, denyAccess);
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(
    page.getByText(counts(indexed, total, indexed, total - indexed)),
  ).toBeVisible();
  assert.equal(await page.evaluate(() => window.graphRuns.length), 4);

  const relatedIds = new Set(
    snapshot.input.relationships.flatMap(({ source, target }) => [
      source,
      target,
    ]),
  );
  const disposable = issueList.issues.find(
    ({ id, parent_issue_id }) =>
      !parent_issue_id &&
      !relatedIds.has(id) &&
      !snapshot.input.issues.some((issue) => issue.parent_issue_id === id),
  );
  assert.ok(disposable);
  await api(`/api/local/v1/issues/${disposable.id}`, "DELETE");
  await expect(
    page.getByText("Graph inputs changed.", { exact: false }),
  ).toBeVisible({ timeout: 15000 });
  await expect(
    page.getByText(
      counts(indexed - 1, total - 1, indexed - 1, total - indexed),
    ),
  ).toBeVisible();
  assert.equal(await page.evaluate(() => window.graphRuns.length), 4);
  await page.getByRole("button", { name: "Regenerate", exact: true }).click();
  await expect.poll(() => page.evaluate(() => window.graphRuns.length)).toBe(5);
  await expect(
    page.getByText("Graph inputs changed.", { exact: false }),
  ).toHaveCount(0);
  const regenerated = await page.evaluate(() => window.graphRuns.at(-1).layout);
  assert.equal(regenerated.nodes.length, indexed - 1);
  assert.ok(regenerated.nodes.every(({ id }) => id !== disposable.id));

  // Switch project while a regeneration request is in flight. The old
  // request may be cancelled by the browser before Playwright can respond.
  let pendingInput;
  const holdInput = (route) => {
    pendingInput = route;
  };
  await page.route(inputUrl, holdInput);
  await page.getByRole("button", { name: "Regenerate", exact: true }).click();
  await expect.poll(() => Boolean(pendingInput)).toBe(true);
  await expect(renderedNodes.first()).toBeVisible();
  await page.getByLabel(otherProjectName, { exact: true }).click();
  await expect(page).toHaveURL(new RegExp(otherProject.id));
  await page.unroute(inputUrl, holdInput);
  await pendingInput.abort().catch(() => {});

  const boardCard = page.locator(`[data-kanban-card="${movableIssue.id}"]`);
  await expect(boardCard).toBeVisible();
  await boardCard.focus();
  await page.keyboard.press("Space", { delay: 100 });
  await expect(boardCard).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("ArrowRight", { delay: 100 });
  await page.keyboard.press("Space", { delay: 100 });
  await expect
    .poll(async () => {
      const { issues } = await api(
        `/api/local/v1/fallback/issues?project_id=${otherProject.id}`,
      );
      return issues.find(({ id }) => id === movableIssue.id)?.status_id;
    })
    .toBe(otherStatuses[1].id);

  await graphTab.click();
  await expect(page.getByText(counts(0, 2, 0, 2))).toBeVisible();
  await expect(renderedNodes).toHaveCount(0);
  await lineageButton.click();
  await expect(page.getByText(counts(2, 2, 0, 0))).toBeVisible();
  await expect(renderedNodes).toHaveCount(2);
  if (snapshot.registered_issue_count !== undefined) {
    await page
      .getByRole("button", { name: "Semantic Map", exact: true })
      .click();
    await expect(
      page.getByText("Layout: 0 valid vectors, 0 placed, 2 unplaced"),
    ).toBeVisible();
    const db = new DatabaseSync(resolve(instance, "data/db.v2.sqlite"));
    try {
      const index = db
        .prepare("SELECT model_fingerprint FROM issue_embedding_index LIMIT 1")
        .get();
      const id = Buffer.from(movableIssue.id.replaceAll("-", ""), "hex");
      const title = Buffer.from(movableIssue.title);
      const length = Buffer.alloc(8);
      length.writeBigUInt64LE(BigInt(title.length));
      const hash = createHash("sha256")
        .update(length)
        .update(title)
        .update(Buffer.of(0))
        .digest();
      db.exec("BEGIN IMMEDIATE");
      db.prepare("INSERT INTO issue_embedding_index VALUES (?, ?, ?)").run(
        id,
        hash,
        index.model_fingerprint,
      );
      db.prepare("INSERT INTO issue_embedding_chunks VALUES (?, 0, ?)").run(
        id,
        Buffer.from(Object.values(vectorById)[0], "base64"),
      );
      db.exec("COMMIT");
    } finally {
      db.close();
    }
    await expect(
      page.getByText(
        "Current index: 1 complete issue registrations, 1 chunks, 1 issues awaiting registration",
      ),
    ).toBeVisible({ timeout: 15000 });
    await expect(
      page.getByText(
        "Previous layout: 0 valid vectors, 0 placed, 2 currently unplaced",
      ),
    ).toBeVisible();
    await page.getByRole("button", { name: "Regenerate", exact: true }).click();
    await expect(
      page.getByText("Layout: 1 valid vectors, 1 placed, 1 unplaced"),
    ).toBeVisible();
  }

  assert.equal(
    await page.evaluate(() => window.graphRuns.length),
    snapshot.registered_issue_count === undefined ? 7 : 8,
  );
  const fixedStatusesVerified = await verifyGraphFixedStatuses({
    page,
    api,
    project: otherProject.id,
    database: resolve(instance, "data/db.v2.sqlite"),
    createIssue: createBoardIssue,
  });
  const launchesBeforeReturn = await page.evaluate(
    () => window.graphRuns.length,
  );
  await page.getByLabel("Lucky Vibe Kanban", { exact: true }).click();
  await expect(page).toHaveURL(new RegExp(project));
  await expect(
    page.getByText(
      counts(indexed - 1, total - 1, indexed - 1, total - indexed),
    ),
  ).toBeVisible();
  assert.equal(
    await page.evaluate(() => window.graphRuns.length),
    launchesBeforeReturn,
  );

  await api("/api/config", "PUT", {
    ...config,
    language: "JA",
    theme: "LIGHT",
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  await page.getByRole("button", { name: "右サイドバーを隠す" }).click();
  await page
    .getByRole("button", { name: "カンバングラフ", exact: true })
    .click();
  await page.getByRole("button", { name: "家系図型", exact: true }).click();
  await expect(
    page.getByText(new RegExp(`表示 ${total - 1} / 全 ${total - 1} 件`)),
  ).toBeVisible({ timeout: 30000 });
  await expect(renderedNodes.first()).toBeVisible();
  await page.getByRole("button", { name: "表示中の Issue を全体表示" }).click();
  await page.screenshot({
    path: resolve(artifacts, "lineage-mobile-light-ja.png"),
  });
  assert.deepEqual(errors, []);

  const distances = candidates.map(({ distance }) => distance);
  const example = semantic.layout.nodes.find(
    ({ id }) => titleById.get(id).simple_id === "LOCAL-496",
  );
  const semanticExample = example
    ? {
        issue: titleById.get(example.id).simple_id,
        neighbors: semantic.layout.nodes
          .filter(({ id }) => id !== example.id)
          .map((node) => [
            node,
            Math.hypot(node.x - example.x, node.y - example.y),
          ])
          .sort((a, b) => a[1] - b[1])
          .slice(0, 5)
          .map(([{ id }, layoutDistance]) => ({
            issue: titleById.get(id).simple_id,
            title: titleById.get(id).title,
            cosineDistance: vectorDistance(
              vectorById[id],
              vectorById[example.id],
            ),
            layoutDistance,
          })),
      }
    : undefined;
  const serverMemory = await readFile(
    `/proc/${server.pid}/status`,
    "utf8",
  ).catch(() => "");
  const report = {
    build: info.build_info,
    fixedStatusesVerified,
    fixture,
    api: {
      generationInput: { bytes: Buffer.byteLength(bytes), ms: apiMs },
      status: { bytes: Buffer.byteLength(lightBytes), ms: statusMs },
      serverRssKiB:
        Number(serverMemory.match(/^VmRSS:\s+(\d+)/m)?.[1]) || undefined,
    },
    semantic: {
      placed: semantic.layout.nodes.length,
      workerMs: semantic.elapsed,
      example: semanticExample,
    },
    lineage: {
      placed: lineage.layout.nodes.length,
      explicit,
      candidates: candidates.length,
      workerMs: lineage.elapsed,
      defaultThreshold,
      shownByDefault: distances.filter(
        (distance) => distance <= defaultThreshold,
      ).length,
      candidateDistances: quantiles(distances),
      recordedDistances: quantiles(known),
      runner: {
        issues: runnerIssues.map(({ simple_id }) => simple_id),
        recordedEdges: runnerRecorded.length,
      },
      example: exampleEdge?.origins.map(({ source, target }) => ({
        source: titleById.get(source).simple_id,
        target: titleById.get(target).simple_id,
        kind: exampleEdge.kind,
      })),
    },
    heapBytes: heap,
    frameMs: {
      maximumThreshold: maximumThresholdFrames,
      defaultThreshold: defaultThresholdFrames,
      zoomedNodeCount,
    },
  };
  await writeFile(
    resolve(artifacts, "metrics.json"),
    JSON.stringify(report, null, 2),
  );
  console.log(JSON.stringify(report, null, 2));
} finally {
  if (browser) await browser.close();
  if (server.exitCode === null && server.signalCode === null) {
    const settled = once(server, "exit");
    server.kill("SIGTERM");
    if (
      !(await Promise.race([
        settled.then(() => true),
        sleep(3000, false, { ref: false }),
      ]))
    ) {
      server.kill("SIGKILL");
      await settled;
    }
  }
  await writeFile(resolve(artifacts, "server.log"), logs);
  await rm(instance, { recursive: true, force: true });
}
