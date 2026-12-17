// No running backend/dev server or shared data. API responses are deterministic mocks.
import assert from "node:assert/strict";
import { build } from "../build-fixture.mjs";
import { chromium, expect } from "@playwright/test";
import { createRequire } from "node:module";
import { mkdir, readFile } from "node:fs/promises";
const root = process.cwd();
const require = createRequire(`${root}/packages/web-core/package.json`);
const bundle = await build({
  entryPoints: ["tests/issue-versions/editor.fixture.tsx"],
  bundle: true,
  write: false,
  format: "iife",
  jsx: "automatic",
  alias: { "@": `${root}/packages/web-core/src` },
  nodePaths: [`${root}/packages/web-core/node_modules`],
  loader: { ".css": "empty", ".woff2": "empty", ".woff": "empty" },
  define: { "import.meta.env": "{}" },
});
const config = require("tailwindcss/loadConfig")(
  `${root}/packages/local-web/tailwind.new.config.js`,
);
const css = await require("postcss")([
  require("tailwindcss")({
    ...config,
    content: [
      `${root}/packages/web-core/src/pages/kanban/IssueVersionEditor.tsx`,
      `${root}/packages/web-core/src/shared/components/MermaidDiagram.tsx`,
      `${root}/packages/ui/src/components/*.tsx`,
    ],
  }),
]).process(
  (
    await readFile("packages/web-core/src/app/styles/new/index.css", "utf8")
  ).replace(/^@(import|config).*$/gm, ""),
  { from: undefined },
);
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.LVK_E2E_CHROMIUM,
  args: ["--no-sandbox"],
});
try {
  const page = await browser.newPage({
    viewport: { width: 1100, height: 800 },
  });
  await page.addInitScript(() => {
    const fetch = window.fetch.bind(window);
    window.issuePatchTransport = [];
    window.fetch = (url, options) => {
      if (options?.method === "PATCH" && String(url).includes("/versions/")) {
        window.issuePatchTransport.push({
          bytes: new TextEncoder().encode(options.body).length,
          keepalive: options.keepalive === true,
        });
      }
      return fetch(url, options);
    };
  });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  let state = {
    current_version_id: "b",
    versions: [
      {
        id: "a",
        issue_id: "issue",
        version_number: 1,
        description: "A original",
        acceptance_criteria: "A criteria",
        acceptance_result: null,
        acceptance_result_updated_at: null,
        revision: 1,
      },
      {
        id: "b",
        issue_id: "issue",
        version_number: 2,
        description: "B original",
        acceptance_criteria: null,
        acceptance_result: null,
        acceptance_result_updated_at: null,
        revision: 1,
      },
    ],
  };
  let releaseSave;
  let autoRelease = false;
  let delayAcknowledgment = false;
  let loseAcknowledgment = false;
  let releaseAcknowledgment;
  let lastPatch;
  let failSave = false;
  let saveStarted = false;
  let gets = 0;
  let getsB = 0;
  const patches = [];
  const cloneRequests = [];
  let failCloneResponse = false;
  const cloneRejections = [];
  let failNextDetail = false;
  let resultCounter = 1;
  function versionList(metadataOnly = false) {
    return {
      ...state,
      versions: state.versions.map(
        ({
          acceptance_criteria,
          acceptance_result,
          description,
          ...version
        }) => (metadataOnly ? version : { ...version, description }),
      ),
    };
  }
  const externalResult = (text) => {
    const updatedAt = `2026-12-03T06:00:00.00${resultCounter++}Z`;
    state.versions[1] = {
      ...state.versions[1],
      acceptance_result: text,
      acceptance_result_updated_at: updatedAt,
    };
    return updatedAt;
  };
  let imported = false;
  const dates = { created_at: "2026-11-26", updated_at: "2026-11-26" };
  let note = {
    id: "note",
    project_id: "project",
    title: "Diagram note",
    body: "",
    revision: 1,
    editor: "fixture",
    change_reason: null,
    ...dates,
  };
  const addition = {
    id: "addition",
    note_id: "note",
    revision: 1,
    kind: "decision",
    heading: "Diagram addition",
    content: "",
    source: "fixture",
    speaker: "fixture",
    recorder: "fixture",
    editor: "fixture",
    referenced_body_revision: 1,
    short_quote: null,
    hidden: false,
    ...dates,
  };
  await page.route("**/*", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname === "/api/projects/project/transfer/report") {
      return route.fulfill({
        json: { success: true, data: imported ? {} : null },
      });
    }
    if (url.pathname.startsWith("/api/projects/project/design-notes")) {
      if (request.method() === "POST") {
        const { operation } = request.postDataJSON();
        assert.equal(operation.action, "update");
        note = { ...note, body: operation.body, revision: note.revision + 1 };
        return route.fulfill({
          json: { success: true, data: { note, addition: null } },
        });
      }
      const data = url.pathname.endsWith("/note")
        ? { note, additions: [addition] }
        : [note];
      return route.fulfill({ json: { success: true, data } });
    }
    if (url.pathname.startsWith("/api/local/v1/issues/issue/versions")) {
      if (request.method() === "GET") {
        gets++;
        const id = url.pathname.split("/").at(-1);
        if (id === "b") getsB++;
        if (id === "b" && failNextDetail) {
          failNextDetail = false;
          return route.fulfill({
            status: 503,
            json: { message: "Version detail temporarily unavailable" },
          });
        }
        return route.fulfill({
          json:
            id === "versions"
              ? versionList(url.searchParams.get("metadata_only") === "true")
              : state.versions.find((item) => item.id === id),
        });
      }
      if (request.method() === "POST" && url.pathname.endsWith("/versions")) {
        const body = request.postDataJSON();
        const source = state.versions.find(
          (item) => item.id === body.source_version_id,
        );
        assert.ok(source);
        assert.equal(typeof body.request_id, "string");
        cloneRequests.push(body);
        const rejection = cloneRejections.shift();
        if (rejection) return route.fulfill(rejection);
        const replay = state.versions.find((item) => item.id === body.request_id);
        if (replay) return route.fulfill({
          json: { ...versionList(), created_version_id: replay.id },
        });
        const created = {
          id: body.request_id,
          issue_id: "issue",
          version_number: state.versions.length + 1,
          description: source?.description ?? "",
          acceptance_criteria: source?.acceptance_criteria ?? null,
          acceptance_result: null,
          acceptance_result_updated_at: null,
          revision: 1,
        };
        state = { ...state, current_version_id: created.id, versions: [...state.versions, created] };
        if (failCloneResponse) {
          failCloneResponse = false;
          return route.abort();
        }
        return route.fulfill({
          json: { ...versionList(), created_version_id: created.id },
        });
      }
      if (request.method() === "PATCH") {
        const body = request.postDataJSON();
        lastPatch = body;
        const id = url.pathname.split("/").at(-1);
        patches.push({ id, body });
        saveStarted = true;
        if (!autoRelease)
          await new Promise((resolve) => {
            releaseSave = resolve;
          });
        const version = state.versions.find((item) => item.id === id);
        const changeResult = Object.hasOwn(body, "acceptance_result");
        if (
          failSave ||
          id !== state.current_version_id ||
          body.expected_revision !== version.revision ||
          (changeResult &&
            (!Object.hasOwn(body, "expected_acceptance_result_updated_at") ||
              body.expected_acceptance_result_updated_at !==
                version.acceptance_result_updated_at))
        )
          return route.fulfill({
            status: 409,
            json: { message: "Version conflict. Unsaved text retained." },
          });
        const update = state.versions.find((item) => item.id === id);
        for (const field of ["description", "acceptance_criteria"])
          if (Object.hasOwn(body, field)) update[field] = body[field];
        if (
          ["description", "acceptance_criteria"].some((field) =>
            Object.hasOwn(body, field),
          )
        )
          update.revision += 1;
        if (changeResult) {
          update.acceptance_result = body.acceptance_result || null;
          update.acceptance_result_updated_at = `2026-12-03T06:00:00.00${resultCounter++}Z`;
        }
        const committed = versionList();
        if (delayAcknowledgment) await new Promise((resolve) => {
          releaseAcknowledgment = resolve;
        });
        if (loseAcknowledgment) {
          loseAcknowledgment = false;
          return route.abort();
        }
        return route.fulfill({ json: committed });
      }
      throw new Error("Unexpected fixture mutation");
    }
    if (url.pathname.startsWith("/api/")) return route.fulfill({ json: {} });
    return route.fulfill({
      contentType: "text/html",
      body: '<!doctype html><div id="root"></div>',
    });
  });
  await page.clock.install();
  await page.goto("https://fixture.invalid/");
  await page.addStyleTag({ content: css.css });
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  const issue = page.getByRole("region", { name: "Issue description" });
  const body = issue
    .locator(".wysiwyg")
    .first()
    .locator('[contenteditable="true"]');
  const criteria = issue
    .getByRole("region", { name: "Acceptance criteria" })
    .locator('[contenteditable="true"]');
  const result = issue
    .getByRole("region", { name: "Acceptance result" })
    .locator('[contenteditable="true"]');
  const tabA = page.getByRole("tab", { name: /^v1/ });
  const tabB = page.getByRole("tab", { name: /^v2/ });
  const copy = page.getByRole("button", { name: "Copy the saved version", exact: true });
  const blur = () => body.evaluate((element) => element.blur());
  const hidden = () => page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event("pagehide"));
  });
  await expect(tabB).toHaveAttribute("aria-selected", "true");
  await expect(tabB).toContainText("Current");
  await expect(body).toHaveText("B original");
  assert.equal(await page.getByRole("button", { name: "Save this version" }).count(), 0);
  await body.focus();
  await hidden();
  await blur();
  assert.equal(patches.length, 0);

  await tabA.click();
  await expect(issue).toContainText("A original");
  await expect(issue).toContainText("A criteria");
  await expect(issue.locator('[contenteditable="true"]')).toHaveCount(0);
  await expect(copy).toBeEnabled();
  await tabB.click();
  await body.fill("B first");
  await hidden();
  await expect.poll(() => saveStarted && !!releaseSave).toBe(true);
  await body.fill("B second");
  await tabA.click();
  await expect(issue).toContainText("A original");
  await hidden();
  autoRelease = true;
  releaseSave();
  await expect.poll(() => state.versions[1].description).toBe("B second");
  assert.deepEqual(patches.map(({id, body}) => [id, body.description]), [
    ["b", "B first"], ["b", "B second"],
  ]);
  assert.equal(state.versions[0].description, "A original");
  await tabB.click();

  // Reverting to the previous base before the ACK is still an edit.
  delayAcknowledgment = true;
  await body.fill("B third");
  await blur();
  await expect.poll(() => !!releaseAcknowledgment).toBe(true);
  await body.fill("B second");
  await tabA.click();
  await tabB.click();
  await expect(body).toHaveText("B second");
  delayAcknowledgment = false;
  releaseAcknowledgment();
  await expect.poll(() => state.versions[1].description).toBe("B second");

  // A lost ACK leaves the reverted draft unconfirmed until manual review.
  await expect(body).toHaveText("B second");
  releaseAcknowledgment = null;
  delayAcknowledgment = true;
  loseAcknowledgment = true;
  await body.fill("B temporary");
  await blur();
  await expect.poll(() => !!releaseAcknowledgment).toBe(true);
  await body.fill("B second");
  delayAcknowledgment = false;
  const beforeAckLoss = getsB;
  releaseAcknowledgment();
  await expect(page.getByRole("alert")).toContainText("Could not confirm the save");
  await expect(body).toHaveText("B second");
  await page.clock.fastForward(30_000);
  assert.equal(getsB, beforeAckLoss);
  const review = page.getByRole("button", { name: "Review saved version" });
  const saved = page.getByRole("region", { name: "Review saved version" });
  const reapply = page.getByRole("button", { name: "Reapply my changes" });
  await review.click();
  await expect(saved).toContainText("B temporary");
  state.versions[1].description = "B peer edit after review";
  state.versions[1].revision++;
  await reapply.click();
  await expect(page.getByRole("alert")).toContainText("Version conflict");
  assert.equal(state.versions[1].description, "B peer edit after review");
  await expect(body).toHaveText("B second");
  await review.click();
  await expect(saved).toContainText("B peer edit after review");
  await reapply.click();
  await expect.poll(() => state.versions[1].description).toBe("B second");

  // A failed background save keeps its source draft, and another hide does not retry it.
  failSave = true;
  await body.fill("B local");
  await hidden();
  await expect(page.getByRole("alert")).toContainText("Version conflict");
  const afterFailure = patches.length;
  await hidden();
  await tabA.click();
  await expect(issue).toContainText("A original");
  assert.equal(patches.length, afterFailure);
  await page.getByRole("link", { name: "Open another Issue" }).click();
  const blocked = page.getByRole("alert").filter({ hasText: "Cannot leave because v2" });
  await expect(blocked).toBeVisible();
  await expect(page.getByRole("heading", { name: "Another Issue" })).toHaveCount(0);
  await blocked.getByRole("button", { name: "Open v2" }).click();
  await expect(body).toHaveText("B local");
  failSave = false;
  state.versions[1].description = "B local";
  state.versions[1].revision++;
  await review.click();
  await expect(saved).toContainText("B local");
  const reviewedB = state.versions[1].revision;
  // Reapply even equal text using the reviewed revision. Preserve follow-up typing.
  autoRelease = false;
  releaseSave = null;
  await reapply.click();
  await expect.poll(() => !!releaseSave).toBe(true);
  await criteria.fill("B follow-up criterion");
  await hidden();
  state.versions[1].description = "B peer edit";
  state.versions[1].revision++;
  autoRelease = true;
  releaseSave();
  await expect(page.getByRole("alert").filter({hasText: "Version conflict"})).toBeVisible();
  assert.equal(state.versions[1].description, "B peer edit");
  assert.deepEqual(patches.at(-1), {
    id: "b", body: { description: "B local", expected_revision: reviewedB },
  });
  await expect(body).toHaveText("B local");
  await expect(criteria).toHaveText("B follow-up criterion");
  await review.click();
  await expect(saved).toContainText("B peer edit");
  await reapply.click();
  await expect.poll(() => state.versions[1].description).toBe("B local");
  assert.equal(state.versions[1].acceptance_criteria, "B follow-up criterion");
  await page.getByRole("link", { name: "Open another Issue" }).click();
  await expect(page.getByRole("heading", { name: "Another Issue" })).toBeVisible();
  await page.getByRole("link", { name: "Return to Issue" }).click();
  await expect(tabB).toHaveAttribute("aria-selected", "true");

  // Independent result-only edits keep the specification revision unchanged.
  await expect(criteria).toHaveText("B follow-up criterion");
  await result.fill("New evidence");
  const beforeResult = state.versions[1].revision;
  await criteria.focus();
  await expect.poll(() => state.versions[1].acceptance_result).toBe("New evidence");
  assert.equal(state.versions[1].revision, beforeResult);
  assert.deepEqual(lastPatch, {
    acceptance_result: "New evidence",
    expected_revision: beforeResult,
    expected_acceptance_result_updated_at: null,
  });
  const resultTime = externalResult("External result");
  failNextDetail = true;
  const beforeRefresh = gets;
  await page.clock.fastForward(30_000);
  await expect.poll(() => gets).toBeGreaterThan(beforeRefresh);
  await page.clock.fastForward(30_000);
  await expect(result).toHaveText("External result");
  await criteria.fill("New criteria");
  await body.focus();
  await expect.poll(() => state.versions[1].acceptance_criteria).toBe("New criteria");
  assert.equal(state.versions[1].acceptance_result_updated_at, resultTime);
  assert.equal(Object.hasOwn(lastPatch, "acceptance_result"), false);

  // A clone waits for source blur, and response loss reuses the request ID.
  await body.fill("Saved before clone");
  failCloneResponse = true;
  await copy.click();
  await expect(page.getByRole("alert")).toBeVisible();
  assert.equal(state.versions.length, 3);
  await page.reload();
  await page.addStyleTag({ content: css.css });
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  await page.getByRole("button", { name: "Retry copy", exact: true }).click();
  await expect(page.getByRole("tab", { name: /^v3/ })).toHaveAttribute("aria-selected", "true");
  assert.deepEqual(cloneRequests[0], cloneRequests[1]);
  assert.equal(state.versions.length, 3);
  assert.equal(state.versions[2].description, "Saved before clone");
  assert.equal(state.versions[2].acceptance_criteria, "New criteria");
  assert.equal(state.versions[2].acceptance_result, null);

  // Uncertainty carries the original key across another attempt. Only the
  // definitive server response unlocks a fresh request.
  cloneRejections.push(
    { status: 502, json: { message: "Same request only" } },
    { status: 400, json: { message: "No version was created.", clone_not_created: true } },
  );
  const beforeRecover = cloneRequests.length;
  await copy.click();
  const retry = page.getByRole("button", { name: "Retry copy", exact: true });
  await expect(retry).toBeEnabled();
  await retry.click();
  await expect(page.getByRole("alert")).toContainText("No version was created");
  await expect(copy).toBeEnabled();
  assert.deepEqual(cloneRequests[beforeRecover], cloneRequests[beforeRecover + 1]);
  assert.equal(state.versions.length, 3);
  await copy.click();
  const tabD = page.getByRole("tab", { name: /^v4/ });
  await expect(tabD).toHaveAttribute("aria-selected", "true");
  assert.notEqual(cloneRequests[beforeRecover].request_id, cloneRequests[beforeRecover + 2].request_id);
  assert.equal(state.versions.length, 4);

  const useSaved = page.getByRole("button", { name: "Use saved version" });
  const adopt = () => {
    const created = {
      ...state.versions.at(-1),
      id: "external-" + state.versions.length,
      version_number: state.versions.length + 1,
      description: "Externally adopted",
      acceptance_result: null,
      acceptance_result_updated_at: null,
    };
    state = { ...state, current_version_id: created.id, versions: [...state.versions, created] };
  };

  // The metadata refresh wins before blur. No PATCH should leave the browser.
  const longDraft = "日本語".repeat(8_000);
  await body.fill(longDraft);
  const beforeLong = patches.length;
  adopt();
  await page.clock.fastForward(30_000);
  await expect(issue.getByRole("alert")).toContainText("changes to v4");
  const draft = issue.getByRole("textbox", { name: "Description", exact: true });
  await expect(draft).toHaveValue(longDraft);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await draft.selectText();
  await page.keyboard.press("Control+c");
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), longDraft);
  await expect(tabD).toHaveAttribute("aria-selected", "true");
  await expect(reapply).toHaveCount(0);
  await expect(copy).toBeDisabled();
  await hidden();
  await page.getByRole("link", { name: "Open another Issue" }).click();
  await expect(issue).toContainText("Cannot leave because v4");
  assert.equal(patches.length, beforeLong);
  await useSaved.click();
  await expect(copy).toBeEnabled();
  await expect(issue).toContainText("Saved before clone");
  await page.getByRole("link", { name: "Open another Issue" }).click();
  await expect(page.getByRole("heading", { name: "Another Issue" })).toBeVisible();
  await page.getByRole("link", { name: "Return to Issue" }).click();

  // A result-only PATCH loses the race. This also covers typing during the save.
  autoRelease = false;
  releaseSave = null;
  await result.fill("Local evidence");
  await hidden();
  await expect.poll(() => !!releaseSave).toBe(true);
  await result.fill("Additional **evidence**");
  await hidden();
  const beforeConflict = patches.length;
  adopt();
  autoRelease = true;
  releaseSave();
  await expect(issue.getByRole("alert")).toContainText("changes to v5");
  await expect(issue.locator("textarea[readonly]")).toHaveValue("Additional **evidence**");
  await expect(reapply).toHaveCount(0);
  await hidden();
  await page.clock.fastForward(30_000);
  assert.equal(patches.length, beforeConflict);
  assert.equal(state.versions[4].acceptance_result, null);
  assert.equal(state.versions[5].acceptance_result, null);
  await useSaved.click();
  await expect(copy).toBeEnabled();

  // A historical copy waits for unsaved evidence on the version it will freeze.
  await page.getByRole("tab", { name: /^v6/ }).click();
  await body.fill(longDraft);
  await hidden();
  await expect.poll(() => state.versions[5].description === longDraft).toBe(true);
  const transport = await page.evaluate(() => window.issuePatchTransport.at(-1));
  assert.ok(transport.bytes > 64 * 1024);
  assert.equal(transport.keepalive, false);
  autoRelease = false;
  releaseSave = null;
  await result.fill("Final review");
  await tabA.click();
  await expect.poll(() => !!releaseSave).toBe(true);
  await copy.click();
  assert.equal(state.versions.length, 6);
  autoRelease = true;
  releaseSave();
  await expect.poll(() => state.versions.length).toBe(7);
  assert.equal(state.versions[5].acceptance_result, "Final review");
  assert.equal(state.versions[6].acceptance_result, null);
  assert.equal(state.versions[6].description, "A original");
  await expect(body).toHaveText("A original");

  // A programmatic copy can start without a preceding blur. A failed result
  // save must prevent the POST, even though the result is never copied.
  failSave = true;
  const beforeCopy = cloneRequests.length;
  await result.fill("Keep this review");
  await copy.evaluate((button) => button.click());
  await expect(issue.getByRole("alert").filter({ hasText: "Version conflict" })).toBeVisible();
  assert.equal(cloneRequests.length, beforeCopy);
  await expect(result).toHaveText("Keep this review");
  failSave = false;
  await review.click();
  await reapply.click();
  await expect.poll(() => state.versions[6].acceptance_result).toBe("Keep this review");

  // A successful PATCH may be acknowledged after a peer adopted a copy.
  // Keep just the later typing when the next poll observes that adoption.
  delayAcknowledgment = true;
  releaseAcknowledgment = null;
  await body.fill("Acknowledged body");
  await blur();
  await expect.poll(() => !!releaseAcknowledgment).toBe(true);
  await body.fill("Typing after submit");
  adopt();
  delayAcknowledgment = false;
  releaseAcknowledgment();
  await expect(issue.getByRole("status").filter({ hasText: "Unsaved" })).toBeVisible();
  await page.clock.fastForward(30_000);
  await expect(draft).toHaveValue("Typing after submit");
  assert.equal(state.versions[6].description, "Acknowledged body");
  assert.equal(state.versions[7].description, "Externally adopted");

  // Visual fixture states at narrow widths and both themes.
  await mkdir("test-results/issue-versions", { recursive: true });
  for (const dark of [false, true]) {
    await page.evaluate(
      (value) => document.documentElement.classList.toggle("dark", value),
      dark,
    );
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({
      path: `test-results/issue-versions/${dark ? "dark" : "light"}-mobile.png`,
      fullPage: true,
    });
  }
  // The unchanged “全体構成” fence from LOCAL-525 and additional document cases.
  const flow = [
    "flowchart TD",
    '    A["上位AI：ChatGPT / Claude"] -->|既存Skill| B["Issue本文・レビュー"]',
    '    A -->|既存Skill| I["Design Note"]',
    '    C["OpenWiki生成エージェント"] -->|INSTRUCTIONS.md| D["OpenWiki"]',
    '    B --> J["Lexical表示層"]',
    "    I --> J",
    '    D --> K["MarkdownPreview"]',
    '    J --> F["共通MermaidDiagram"]',
    "    K --> F",
    '    B --> E["Issue Archive"]',
    '    E --> G["GitHub Markdown"]',
    '    F --> H["LVK上の図解表示"]',
  ].join("\n");
  const fence = (source) => "```mermaid\n" + source + "\n```";
  const sequence =
    "sequenceDiagram\n    %% Preserve \\_literal\n    Client->>Server: Read markdown";
  const invalid = "flowchart TD\n    X[";
  const diagramBody = [
    "## Overview",
    fence(flow),
    fence(sequence),
    fence(invalid),
    "Text after the diagrams.",
  ].join("\n\n");
  const alternative = fence(
    [
      "stateDiagram-v2",
      "    [*] --> Ready",
      "    Ready --> Step1",
      ...Array.from(
        { length: 23 },
        (_, i) => `    Step${i + 1} --> Step${i + 2}`,
      ),
    ].join("\n"),
  );
  const strictChart = fence(
    [
      "---",
      "config:",
      "  securityLevel: loose",
      "---",
      "flowchart TD",
      '  A["Preview label"]',
      "  click A mermaidFixtureCallback",
      '  B["Link label"]',
      '  click B href "javascript:void(0)"',
    ].join("\n"),
  );
  state.versions = state.versions.slice(0, 2);
  state.current_version_id = "b";
  state.versions[0].description = alternative;
  state.versions[1].description = diagramBody;
  note.body = fence(sequence);
  addition.content = alternative;
  await page.setViewportSize({ width: 390, height: 844 });
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.reload();
  await page.addStyleTag({ content: css.css });
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  await expect(page.locator("#current-description")).toHaveText(diagramBody);
  await page.evaluate(() => window.setMermaid(true));
  const wiki = page.getByRole("region", { name: "Wiki" });
  const defaultEditor = page.getByRole("region", { name: "Default editor" });
  const diagrams = issue.locator("[data-mermaid-preview] svg[id]");
  await expect(diagrams).toHaveCount(2);
  await expect(diagrams.first()).toContainText("Design Note");
  await expect(diagrams.nth(1)).toContainText("Read markdown");
  await expect(wiki.locator("svg[id]")).toHaveCount(2);
  await expect(
    defaultEditor.locator("code[data-language=mermaid]"),
  ).toHaveCount(3);
  await expect(defaultEditor.locator("svg[id]")).toHaveCount(0);
  await expect(issue.locator("[data-mermaid-preview] pre")).toHaveText(invalid);
  await expect(issue.getByText("Text after the diagrams.")).toBeVisible();
  assert.equal(
    await diagrams
      .first()
      .evaluate(
        (svg) => svg.getBoundingClientRect().right <= window.innerWidth,
      ),
    true,
  );
  const lightId = await diagrams.first().getAttribute("id");
  const lightStyles = await diagrams.first().locator("style").textContent();
  await page.getByRole("button", { name: "Toggle theme" }).click();
  await expect(diagrams.first()).not.toHaveAttribute("id", lightId);
  const darkId = await diagrams.first().getAttribute("id");
  const darkStyles = await diagrams.first().locator("style").textContent();
  assert.notEqual(
    darkStyles.replaceAll(darkId, ""),
    lightStyles.replaceAll(lightId, ""),
  );
  await issue
    .getByRole("button", { name: "Copy as Markdown", exact: true })
    .first()
    .click();
  assert.equal(
    await page.evaluate(() => navigator.clipboard.readText()),
    diagramBody,
  );
  await tabA.click();
  await expect(diagrams).toHaveCount(1);
  await expect(diagrams.first()).toContainText("Step24");
  await tabB.click();
  await expect(diagrams).toHaveCount(2);
  const editToggle = page.getByRole("button", { name: "Toggle Issue editing" });
  await editToggle.click();
  const code = body.locator("code[data-language=mermaid]").first();
  await expect(code).toBeVisible();
  assert.equal(await diagrams.count(), 0);
  await code.click();
  await page.keyboard.press("Control+End");
  await page.keyboard.insertText(" Updated.");
  await blur();
  const edited = diagramBody.replace(
    "after the diagrams.",
    "after the diagrams. Updated.",
  );
  await expect.poll(() => state.versions[1].description).toBe(edited);
  await editToggle.click();
  await expect(diagrams).toHaveCount(2);
  await editToggle.click();
  await expect(code).toBeVisible();
  await expect(body).toContainText("Updated.");
  await editToggle.click();
  await copy.click();
  await expect(page.getByRole("tab", { name: /^v3/ })).toHaveAttribute("aria-selected", "true");
  assert.equal(state.versions.find((item) => item.id === state.current_version_id).description, edited);
  await expect(diagrams).toHaveCount(2);

  await page.getByRole("button", { name: "Diagram note" }).click();
  const noteBody = page.getByTestId("note-body");
  await expect(noteBody.locator("svg[id]")).toContainText("Read markdown");
  await expect(
    page.getByTestId("note-addition").locator("svg[id]"),
  ).toContainText("Ready");
  await page.getByRole("button", { name: "Edit body", exact: true }).click();
  const noteEditor = page.getByTestId("note-body-editor");
  const noteDraft = fence(flow);
  await expect(noteEditor.locator("textarea")).toHaveValue(note.body);
  await noteEditor.locator("textarea").fill(noteDraft);
  await noteEditor.getByRole("tab", { name: "Preview" }).click();
  await expect(noteEditor.locator("svg[id]")).toContainText("Design Note");
  assert.equal(note.body, fence(sequence));
  await noteEditor.getByRole("tab", { name: "Edit" }).click();
  await expect(noteEditor.locator("textarea")).toHaveValue(noteDraft);
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(noteBody.locator("svg[id]")).toContainText("Design Note");
  assert.equal(note.body, noteDraft);

  await page.getByRole("button", { name: "Edit body", exact: true }).click();
  await page.evaluate(() => {
    window.mermaidFixtureCalls = 0;
    window.mermaidFixtureCallback = () => window.mermaidFixtureCalls++;
  });
  await noteEditor.locator("textarea").fill(strictChart);
  await noteEditor.getByRole("tab", { name: "Preview" }).click();
  const strictDiagram = noteEditor.locator("svg[id]");
  await expect(strictDiagram).toContainText("Preview label");
  await expect(strictDiagram.locator("[onclick]")).toHaveCount(0);
  assert.equal(
    await strictDiagram
      .locator("a")
      .evaluateAll((links) =>
        links.some((link) =>
          /javascript:/i.test(
            link.getAttribute("href") ?? link.getAttribute("xlink:href") ?? "",
          ),
        ),
      ),
    false,
  );
  await strictDiagram.getByText("Preview label").click();
  assert.equal(await page.evaluate(() => window.mermaidFixtureCalls), 0);

  imported = true;
  await page.reload();
  await page.addStyleTag({ content: css.css });
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  await expect(page.locator("#current-description")).toHaveText(edited);
  await page.evaluate(() => window.setMermaid(true));
  await expect(issue.getByText(/flowchart TD/)).toBeVisible();
  await expect(diagrams).toHaveCount(0);
  assert.deepEqual(errors, []);
  console.log(
    "PASS: blur/hidden/pagehide, read-only history and pinned reapply CAS, ordered delayed saves, tab isolation, conflict retention, result-only refresh, failed detail recovery, cross-tab navigation notice, UTF-8 background save, adoption change, and clone recovery",
  );
  console.log(
    "PASS: Issue version and Design Note diagrams, Wiki preview, exact Markdown copy and saves, light/dark, narrow width, syntax fallback, default-off and imported inert display",
  );
} finally {
  await browser.close();
}
