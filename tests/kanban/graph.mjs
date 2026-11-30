// Real HTTP and browser integration on a disposable database. The
// source DB connection is read-only and only graph fixture rows are copied.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { chromium, expect } from "@playwright/test";

import { DatabaseSync, backup } from "node:sqlite";
import { verifyGraphFixedStatuses } from "./graph-fixed-statuses.mjs";
import { measureGraphPan } from "./graph-pan.mjs";
import { verifyGraphQueryInput } from "./graph-query-input.mjs";
import { verifyGraphSelectionActions } from "./graph-selection-actions.mjs";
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
const counts = (shown, total) => `${shown} shown / ${total} issues`;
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
  const { eligible: total, eligibleRelationships: recorded } = fixture;
  assert.ok(total > 0);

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
  const boardIssues = await api(
    `/api/local/v1/fallback/issues?project_id=${project}&scope=all`,
  );
  assert.equal(boardIssues.issues.length, fixture.total);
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
  const url = `/api/projects/${project}/kanban-graph`;
  const start = performance.now();
  const fullResponse = await fetch(base + url + "?include_input=true");
  assert.equal(fullResponse.headers.get("cache-control"), "no-store");
  const bytes = await fullResponse.text();
  const apiMs = performance.now() - start;
  assert.equal(fullResponse.status, 200, bytes.slice(0, 400));
  const snapshot = JSON.parse(bytes).data;
  const graphIds = new Set(snapshot.issue_ids);
  const issueList = {
    issues: boardIssues.issues.filter(({ id }) => graphIds.has(id)),
  };
  const titleById = new Map(issueList.issues.map((issue) => [issue.id, issue]));
  assert.equal(titleById.size, total);
  const retainedIssue = issueList.issues.find((issue) => issue.archived);
  assert.ok(retainedIssue);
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
  assert.equal(snapshot.issue_ids.length, total);
  assert.equal(snapshot.input.relationships.length, recorded);
  assert.equal(snapshot.input.vectors, undefined);
  assert.ok(snapshot.code_history);
  const lightStart = performance.now();
  const lightResponse = await fetch(base + url);
  const lightBytes = await lightResponse.text();
  const statusMs = performance.now() - lightStart;
  assert.equal(lightResponse.status, 200, lightBytes.slice(0, 400));
  const light = JSON.parse(lightBytes).data;
  assert.equal(light.revision, snapshot.revision);
  assert.equal(light.input, undefined);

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
        if (message.input?.issues) {
          const start = performance.now();
          this.addEventListener(
            "message",
            ({ data }) => {
              if (data.layout)
                window.graphRuns.push({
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
  await expect(page.getByText(counts(total, total))).toBeVisible({
    timeout: 30000,
  });
  const viewport = page.locator(".react-flow__viewport");
  const renderedNodes = page.locator(".react-flow__node:has(button:enabled)");
  const renderedEdges = page.locator(".react-flow__edge:not(.graph-hidden)");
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
  const reset = page.getByRole("button", { name: "Reset to initial view" });
  await page.screenshot({
    path: resolve(artifacts, "lineage-initial-desktop-dark.png"),
  });
  await reset.click();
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
  await expect
    .poll(() => viewport.evaluate((el) => el.style.transform))
    .toBe(initial);

  const lineage = await page.evaluate(() => window.graphRuns[0]);
  const placedIds = new Set(lineage.layout.nodes.map(({ id }) => id));
  assert.deepEqual(placedIds, new Set(snapshot.issue_ids));
  const search = page.getByPlaceholder("Search issues...");
  const numberAndTitle = renderedNodes.first().locator("button");
  const label = await numberAndTitle.getAttribute("title");
  const issueNumber = label.split(" ")[0];
  const shownFromServer = titleById.get(
    await renderedNodes.first().getAttribute("data-id"),
  );
  assert.ok(label.includes(shownFromServer.title));
  const visibleDates = page.locator(".react-flow time");
  const cardPosition = (node) =>
    node.evaluate((element) => {
      const { e, f } = new DOMMatrix(element.style.transform);
      return { x: e, y: f };
    });
  const baseById = new Map(lineage.layout.nodes.map((node) => [node.id, node]));
  const checkbox = page.getByRole("checkbox", {
    name: "Include related issues",
  });
  const expectResultCardsInside = async (expectedIds) => {
    await expect
      .poll(() =>
        renderedNodes.evaluateAll((elements) =>
          elements.map((element) => element.dataset.id).sort(),
        ),
      )
      .toEqual([...expectedIds].sort());
    const bounds = await graph.evaluate((root) => {
      const area = root.getBoundingClientRect();
      const pane = root
        .closest("[data-kanban-graph-region]")
        ?.querySelector("[data-kanban-graph-occlusion]")
        ?.getBoundingClientRect();
      return {
        left: area.left,
        right:
          pane?.width && pane.left >= area.left
            ? Math.min(area.right, pane.left)
            : area.right,
        top: area.top + 24, // The date axis occupies the top of the canvas.
        bottom: area.bottom,
      };
    });
    const cards = await renderedNodes.evaluateAll((elements) =>
      elements.map((element) => {
        const { left, top, right, bottom } = element.getBoundingClientRect();
        return { id: element.dataset.id, left, top, right, bottom };
      }),
    );
    for (const { id, left, top, right, bottom } of cards) {
      assert.ok(left >= bounds.left + 23 && top >= bounds.top + 23, id);
      assert.ok(right <= bounds.right - 23 && bottom <= bounds.bottom - 23, id);
    }
  };
  await checkbox.uncheck();
  if (!process.env.LVK_GRAPH_PAN_ONLY) {
    const queryPage = await page.context().newPage();
    try {
      const numericIssue =
        issueList.issues.find((issue) => issue.simple_id === "LOCAL-332") ??
        shownFromServer;
      await verifyGraphQueryInput(
        queryPage,
        base + `/projects/${project}/graph`,
        numericIssue,
      );
      const graphUrl = base + `/projects/${project}/graph`;
      const child = snapshot.input.issues.find(({ parent_issue_id }) =>
        graphIds.has(parent_issue_id),
      );
      if (child) {
        const anchor = child.parent_issue_id;
        await queryPage.goto(
          `${graphUrl}?scope=all&anchor=${anchor}&issue=${anchor}`,
        );
        const action = queryPage.getByRole("button", {
          name: "Use this card as the starting point",
        });
        await expect(action).toHaveCount(0);
        await queryPage
          .getByRole("button", { name: "Reset to initial view" })
          .click();
        await queryPage
          .locator(
            `.react-flow__node[data-id="${child.id}"] > .graph-issue-card`,
          )
          .click();
        await expect(action).toBeVisible();
        assert.equal(
          new URL(queryPage.url()).searchParams.get("anchor"),
          anchor,
        );
        await action.focus();
        await queryPage.keyboard.press("Enter");
        await expect
          .poll(() => new URL(queryPage.url()).searchParams.get("anchor"))
          .toBe(child.id);
        assert.equal(
          new URL(queryPage.url()).searchParams.get("issue"),
          child.id,
        );
        await expect(action).toHaveCount(0);
        await queryPage.goBack();
        await expect(action).toBeVisible();
        await verifyGraphSelectionActions(queryPage, {
          graphUrl,
          issue: titleById.get(child.id),
          neighbor: anchor,
          savedFilter: child.id !== retainedIssue.id ? saved.id : undefined,
        });
      }
      const title = "MCP · 2.0";
      await queryPage.goto(
        `${graphUrl}?issues=${numericIssue.id}&title=${encodeURIComponent(title)}`,
      );
      await expect(
        queryPage.getByRole("heading", { name: title + " 1 issue" }),
      ).toBeVisible();
    } finally {
      await queryPage.close();
    }
  }

  const archived = issueList.issues.filter((issue) => issue.archived);
  const archiveTab = page.getByRole("button", {
    name: "Archived",
    exact: true,
  });
  const allTab = page.getByRole("button", { name: "All", exact: true });
  await archiveTab.click();
  await expectResultCardsInside(archived.map(({ id }) => id));
  await search.fill(retainedIssue.title);
  await expectResultCardsInside([retainedIssue.id]);
  await search.clear();
  await expectResultCardsInside(archived.map(({ id }) => id));
  await allTab.click();
  await expect
    .poll(() => viewport.evaluate((element) => element.style.transform))
    .toBe(initial);
  await search.fill(shownFromServer.title);
  await expectResultCardsInside([shownFromServer.id]);
  await expect(renderedNodes).toHaveCount(1);
  const chosen = renderedNodes.first();
  const chosenId = await chosen.getAttribute("data-id");
  await expect(visibleDates).toHaveCount(1);
  assert.deepEqual(await cardPosition(chosen), {
    x: 0,
    y: 0,
  });
  await chosen.locator("button").click();
  await expect
    .poll(() => new URL(page.url()).searchParams.get("issue"))
    .toBe(chosenId);
  await page.goBack();
  await expect(search).toBeVisible();
  await search.fill("LOCAL540 fixture with no matches");
  await expect(page.getByText(counts(0, total))).toBeVisible();
  await expect(visibleDates).toHaveCount(0);
  await expect(renderedNodes).toHaveCount(0);
  await search.clear();
  await expect(page.getByText(counts(total, total))).toBeVisible();
  await reset.click();
  for (const node of await renderedNodes.all()) {
    const id = await node.getAttribute("data-id");
    const { x, y } = baseById.get(id);
    assert.deepEqual(await cardPosition(node), { x, y });
  }
  assert.equal(await page.evaluate(() => window.graphRuns.length), 1);

  if (!process.env.LVK_GRAPH_PAN_ONLY) {
    await reset.click();
    const clickableCard = (skip) =>
      renderedNodes.evaluateAll((nodes, skip) => {
        const area = document
          .querySelector(".react-flow")
          .getBoundingClientRect();
        return nodes
          .flatMap((node) => {
            const box = node.querySelector("button").getBoundingClientRect();
            const x = box.left + box.width / 2;
            const y = box.top + box.height / 2;
            return node.dataset.id !== skip &&
              x > area.left &&
              x < area.right &&
              y > area.top + 24 &&
              y < area.bottom &&
              node.contains(document.elementFromPoint(x, y))
              ? [{ id: node.dataset.id, x, y }]
              : [];
          })
          .sort((a, b) => b.x - a.x)[0];
      }, skip);
    const target = await clickableCard(null);
    assert.ok(
      target,
      "Expected a clickable rightmost card in the initial view",
    );
    await page.mouse.click(target.x, target.y);
    const close = page.getByRole("button", {
      name: "Close panel",
      exact: true,
    });
    await expect(close).toBeVisible();
    const selected = page.locator(
      `.react-flow__node[data-id="${target.id}"] button:enabled`,
    );
    await expect
      .poll(async () => {
        const box = (await selected.count())
          ? await selected.boundingBox()
          : null;
        const area = await graph.boundingBox();
        return Boolean(
          box &&
            area &&
            box.x >= area.x - 1 &&
            box.x + box.width <= area.x + area.width + 1 &&
            box.y >= area.y + 23 &&
            box.y + box.height <= area.y + area.height + 1,
        );
      })
      .toBe(true);
    const canvas = await graph.elementHandle();
    for (const width of [740, 1440]) {
      await page.setViewportSize({ width, height: 960 });
      await expect(close).toBeVisible();
      assert.equal(
        await canvas.evaluate((element) => element.isConnected),
        true,
      );
    }
    await expect(page.locator("[data-graph-opening]")).toHaveCount(0);
    const details = page.locator("#kanban-right");
    const canvasTop = () =>
      graph.evaluate((element) => element.getBoundingClientRect().top);
    const splitTop = await canvasTop();
    const width = async () => (await details.boundingBox())?.width;
    const openWidth = await width();
    const pane = page.locator(".react-flow__pane");
    const background = await pane.evaluate((element) => {
      const box = element.getBoundingClientRect();
      for (const x of [12, 32, 56, 94]) {
        for (const y of [32, 50, 82, 140]) {
          if (
            document.elementFromPoint(box.left + x, box.top + y) === element
          ) {
            return { x: box.left + x, y: box.top + y };
          }
        }
      }
    });
    assert.ok(background, "Expected background inside the narrowed canvas");
    await page.mouse.click(background.x, background.y);
    await expect(page.getByText(counts(total, total))).toBeVisible();
    await expect
      .poll(() => new URL(page.url()).searchParams.get("issue"))
      .toBeNull();
    await expect(details.getByRole("button")).toHaveCount(1);
    assert.equal(await width(), openWidth);

    assert.equal(await canvasTop(), splitTop);
    if (total >= 100) {
      const mounted = await page.locator(".react-flow__node").count();
      assert.ok(
        mounted < total,
        "Graph culling should keep offscreen cards unmounted",
      );
    }
    const next = await clickableCard(target.id);
    assert.ok(next, "Expected a second clickable card");
    await page.mouse.click(next.x, next.y);
    await expect
      .poll(() => new URL(page.url()).searchParams.get("issue"))
      .toBe(next.id);
    assert.equal(await width(), openWidth);
    assert.equal(await canvasTop(), splitTop);
    await close.click();
    await expect(details).toHaveCount(0);
    await expect
      .poll(() => new URL(page.url()).searchParams.get("issue"))
      .toBeNull();

    assert.equal(await canvas.evaluate((element) => element.isConnected), true);
    await canvas.dispose();
    assert.equal(await page.evaluate(() => window.graphRuns.length), 1);
  }

  const savedSelect = page.getByRole("combobox", { name: "Saved filter" });
  if (!process.env.LVK_GRAPH_PAN_ONLY) {
    await reset.click();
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
    await other.click();
    await expect
      .poll(() => new URL(page.url()).searchParams.get("issue"))
      .toBe(detailId);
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
      await expect
        .poll(() => new URL(page.url()).searchParams.get("issue"))
        .toBe(detailId);
    } finally {
      releaseEvaluation();
    }
    await expect
      .poll(() => new URL(page.url()).pathname)
      .toBe(`/projects/${project}/graph`);
    await expect
      .poll(() => new URL(page.url()).searchParams.get("issue"))
      .toBeNull();
    assert.equal(new URL(page.url()).searchParams.get("savedFilter"), saved.id);
    await expect(closeDetail).toHaveCount(0);
    await expect(
      renderedNodes.locator(`[title^="${titleById.get(detailId).simple_id} "]`),
    ).toHaveCount(0);
    await page.unroute(evaluationUrl);
    await reset.click();
    const kept = renderedNodes.locator(
      `button[title^="${retainedIssue.simple_id} "]`,
    );
    await expect(kept).toBeVisible();
    await expect(visibleDates).toHaveCount(1);
    assert.deepEqual(await cardPosition(kept.locator("..")), {
      x: 0,
      y: 0,
    });
    assert.equal(await page.evaluate(() => window.graphRuns.length), 1);
    await savedSelect.selectOption("__none__");
    await reset.click();
  }

  await savedSelect.selectOption(saved.id);
  await expect(page.getByText(counts(1, total))).toBeVisible();
  await reset.click();
  await expect(renderedNodes).toHaveCount(1);
  await expect(renderedNodes.first()).toHaveAttribute(
    "data-id",
    retainedIssue.id,
  );
  await savedSelect.selectOption("__none__");
  await expect(page.getByText(counts(total, total))).toBeVisible();
  assert.equal(await page.evaluate(() => window.graphRuns.length), 1);

  await expect(renderedEdges.first()).toBeAttached();
  await reset.click();
  const exampleEdge = lineage.layout.edges.find(({ kind, origins }) =>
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
  const explicit = lineage.layout.edges.length;
  await expect(page.getByRole("slider")).toHaveCount(0);
  await expect(
    page.locator(".react-flow__edge.graph-code:not(.graph-hidden)"),
  ).toHaveCount(0);
  const panFrames = await measureGraphPan(page, reset, "default", {
    total: explicit,
    code: 0,
  });
  if (process.env.LVK_GRAPH_PAN_ONLY) {
    const sourceSha = execFileSync("git", ["rev-parse", "HEAD"], {
      encoding: "utf8",
    }).trim();
    if (panFrames.profile) {
      await writeFile(
        resolve(artifacts, "default.cpuprofile"),
        JSON.stringify(panFrames.profile),
      );
      delete panFrames.profile;
    }
    const result = {
      sourceSha,
      build: info.build_info,
      fixture,
      nodes: lineage.layout.nodes.length,
      pan: panFrames,
    };
    await writeFile(
      resolve(artifacts, "pan.json"),
      JSON.stringify(result, null, 2),
    );
    console.log(JSON.stringify(result, null, 2));
    break run;
  }

  await search.fill(shownFromServer.title);
  await expectResultCardsInside([shownFromServer.id]);
  const camera = () =>
    viewport.evaluate((element) => {
      const { a, e, f } = new DOMMatrix(element.style.transform);
      return { zoom: a, x: e, y: f };
    });
  const autoFit = await camera();
  await graph.focus();
  await page.keyboard.press("=");
  await expect
    .poll(async () => (await camera()).zoom)
    .toBeGreaterThan(autoFit.zoom);
  const zoomedResults = await camera();
  await page.keyboard.press("ArrowRight");
  await expect
    .poll(async () => (await camera()).x)
    .toBeCloseTo(zoomedResults.x - 80);
  await expect(
    page.getByRole("button", { name: "Regenerate", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Conversation", exact: true }),
  ).toHaveCount(0);
  const paneOpener = page.getByRole("button", { name: "Open graph side pane" });
  await paneOpener.click();
  await expect(
    page.getByRole("tab", { name: "Conversation", exact: true }),
  ).toHaveAttribute("aria-selected", "true");
  assert.equal(new URL(page.url()).searchParams.get("issue"), null);
  await page
    .getByRole("button", { name: "Close graph side pane", exact: true })
    .click();
  const manualCamera = await camera();
  await page.getByRole("button", { name: "Project menu", exact: true }).click();
  await page
    .getByRole("menuitem", { name: "Edit project settings", exact: true })
    .click();
  const settings = page.getByRole("dialog");
  await settings
    .getByRole("button", { name: "Kanban Graph", exact: true })
    .click();
  const refreshed = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return (
      response.ok() &&
      url.pathname.endsWith("/kanban-graph") &&
      url.searchParams.get("refresh_history") === "true"
    );
  });
  await settings
    .getByRole("button", { name: "Regenerate", exact: true })
    .click();
  await refreshed;
  await expect(
    settings.getByText("Graph refresh requested.", { exact: true }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(settings).toHaveCount(0);
  assert.deepEqual(await camera(), manualCamera);
  assert.equal(await page.evaluate(() => window.graphRuns.length), 1);
  const graphStatus = "**/kanban-graph";
  const updateFailure = page.getByText("The graph update failed.", {
    exact: false,
  });
  const canvasBefore = await graph.elementHandle();
  let pollFailure = 500;
  await page.route(graphStatus, (route) =>
    pollFailure
      ? route.fulfill({ status: pollFailure, json: { success: false } })
      : route.continue(),
  );
  await expect(updateFailure).toBeVisible({ timeout: 20000 });
  assert.equal(await canvasBefore.evaluate((el) => el.isConnected), true);
  assert.deepEqual(await camera(), manualCamera);
  await expect(page.getByText(counts(1, total))).toBeVisible();
  pollFailure = 0;
  await expect(updateFailure).toHaveCount(0, { timeout: 20000 });
  assert.deepEqual(await camera(), manualCamera);

  await page.context().setOffline(true);
  try {
    await expect(updateFailure).toBeVisible({ timeout: 20000 });
    assert.equal(await canvasBefore.evaluate((el) => el.isConnected), true);
    assert.deepEqual(await camera(), manualCamera);
  } finally {
    await page.context().setOffline(false);
  }
  await expect(updateFailure).toHaveCount(0, { timeout: 20000 });
  assert.deepEqual(await camera(), manualCamera);

  pollFailure = 403;
  const denied = page.waitForResponse(
    (response) =>
      response.status() === 403 && response.url().endsWith("/kanban-graph"),
  );
  await denied;
  await expect(graph).toHaveCount(0);
  pollFailure = 500;
  const deniedThenTransient = page.waitForResponse(
    (response) =>
      response.status() === 500 && response.url().endsWith("/kanban-graph"),
  );
  await deniedThenTransient;
  await expect(graph).toHaveCount(0);
  await canvasBefore.dispose();

  // A fresh graph detail link must wait for that visit's authorization too.
  const directLink = await page.context().newPage();
  try {
    await directLink.route(graphStatus, (route) =>
      route.fulfill({ status: 500, json: { success: false } }),
    );
    await directLink.goto(
      base + `/projects/${project}/graph?issue=${shownFromServer.id}`,
    );
    await expect(
      directLink.getByText("The graph could not be loaded.", { exact: false }),
    ).toBeVisible({ timeout: 20000 });
    await expect(
      directLink.getByLabel("Issue graph", { exact: true }),
    ).toHaveCount(0);
    await expect(directLink.locator("#kanban-right")).not.toContainText(
      shownFromServer.simple_id,
    );
    await directLink.unroute(graphStatus);
    await expect(
      directLink.getByLabel("Issue graph", { exact: true }),
    ).toBeVisible({ timeout: 20000 });
    await expect(directLink.locator("#kanban-right")).toContainText(
      shownFromServer.simple_id,
    );
  } finally {
    await directLink.close();
  }

  // A new visit may not reuse the previous authorization on a failed check.
  await page.getByRole("button", { name: "Kanban board", exact: true }).click();
  await graphTab.click();
  await expect(
    page.getByText("The graph could not be loaded.", { exact: false }),
  ).toBeVisible();
  await expect(graph).toHaveCount(0);
  await page.unroute(graphStatus);
  await expect(page.getByText(counts(1, total))).toBeVisible({
    timeout: 20000,
  });
  await search.clear();
  await expect(page.getByText(counts(total, total))).toBeVisible();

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
  await expect(page.getByText(counts(total - 1, total - 1))).toBeVisible({
    timeout: 15000,
  });
  await expect
    .poll(() =>
      page.evaluate(() => window.graphRuns.at(-1)?.layout.nodes.length),
    )
    .toBe(total - 1);
  const regenerated = await page.evaluate(() => window.graphRuns.at(-1).layout);
  assert.ok(regenerated.nodes.every(({ id }) => id !== disposable.id));

  await page.getByLabel(otherProjectName, { exact: true }).click();
  await expect(page).toHaveURL(new RegExp(otherProject.id));
  await page.getByRole("button", { name: "Kanban board", exact: true }).click();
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
  await expect(page.getByText(counts(2, 2))).toBeVisible();
  await expect(renderedNodes).toHaveCount(2);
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
  if (!new URL(page.url()).pathname.endsWith("/graph")) await graphTab.click();
  await expect(page.getByText(counts(total - 1, total - 1))).toBeVisible();
  assert.equal(
    await page.evaluate(() => window.graphRuns.length),
    launchesBeforeReturn,
  );

  const selectedPage = await page.context().newPage();
  try {
    const ordered = regenerated.nodes.toSorted((a, b) => a.x - b.x);
    const selectedIds = [ordered[0].id, ordered.at(-1).id];
    const selectionQuery = new URLSearchParams({
      issues: [...selectedIds, selectedIds[0], "invalid"].join(","),
      title: "Selected across dates",
    });
    await selectedPage.goto(
      base + `/projects/${project}/graph?${selectionQuery}`,
    );
    const selectionHeading = selectedPage.getByRole("heading", {
      name: "Selected across dates",
    });
    await expect(selectionHeading).toBeVisible();
    await expect(selectedPage.getByText(counts(2, total - 1))).toBeVisible();
    const selectionViewport = () =>
      selectedPage
        .locator(".react-flow__viewport")
        .evaluate((element) => element.style.transform);
    const selectedPosition = await selectionViewport();
    await selectedPage.getByRole("button", { name: "Whole graph" }).click();
    await expect(
      selectedPage.getByText(counts(total - 1, total - 1)),
    ).toBeVisible();
    await selectedPage.getByRole("button", { name: "Selected 2" }).click();
    await expect(selectionHeading).toBeVisible();
    await expect(selectedPage.getByText(counts(2, total - 1))).toBeVisible();
    assert.ok(await selectionViewport());
    assert.ok(selectedPosition);
  } finally {
    await selectedPage.close();
  }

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
  await expect(
    page.getByText(new RegExp(`表示 ${total - 1} / 全 ${total - 1} 件`)),
  ).toBeVisible({ timeout: 30000 });
  await expect(renderedNodes.first()).toBeVisible();
  await page.getByRole("button", { name: "初期ビューに戻す" }).click();
  await page.screenshot({
    path: resolve(artifacts, "lineage-mobile-light-ja.png"),
  });
  assert.deepEqual(errors, []);

  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Performance.enable");
  const heap = (await cdp.send("Performance.getMetrics")).metrics.find(
    ({ name }) => name === "JSHeapUsedSize",
  )?.value;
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
    lineage: {
      placed: lineage.layout.nodes.length,
      explicit,
      workerMs: lineage.elapsed,
      codeHistory: snapshot.code_history.coverage,
      example: exampleEdge?.origins.map(({ source, target }) => ({
        source: titleById.get(source).simple_id,
        target: titleById.get(target).simple_id,
        kind: exampleEdge.kind,
      })),
    },
    heapBytes: heap,
    frameMs: { pan: panFrames },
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
