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
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  let state = {
    current_version_id: "a",
    current_revision: 1,
    versions: [
      {
        id: "a",
        issue_id: "issue",
        name: "draft1",
        description: "A original",
        revision: 1,
      },
      {
        id: "b",
        issue_id: "issue",
        name: "draft2",
        description: "B original",
        revision: 1,
      },
    ],
  };
  let releaseSave;
  let autoRelease = false;
  let lastPatch;
  let failSave = false;
  let saveStarted = false;
  let gets = 0;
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
        return route.fulfill({ json: state });
      }
      if (request.method() === "POST" && url.pathname.endsWith("/versions")) {
        const body = request.postDataJSON();
        const source = state.versions.find(
          (item) => item.id === body.source_version_id,
        );
        const created = {
          id: source ? "copy" : "c",
          issue_id: "issue",
          name: body.name,
          description: source?.description ?? "",
          revision: 1,
        };
        state = { ...state, versions: [...state.versions, created] };
        return route.fulfill({
          json: { ...state, created_version_id: created.id },
        });
      }
      if (request.method() === "PATCH") {
        if (failSave)
          return route.fulfill({
            status: 409,
            json: { message: "Version conflict. Unsaved text retained." },
          });
        const body = request.postDataJSON();
        lastPatch = body;
        const id = url.pathname.split("/").at(-1);
        const version = state.versions.find((item) => item.id === id);
        assert.equal(body.expected_revision, version.revision);
        saveStarted = true;
        if (!autoRelease)
          await new Promise((resolve) => {
            releaseSave = resolve;
          });
        state = {
          ...state,
          versions: state.versions.map((item) =>
            item.id === id
              ? {
                  ...item,
                  name: body.name,
                  ...(Object.hasOwn(body, "description")
                    ? { description: body.description }
                    : {}),
                  revision: item.revision + 1,
                }
              : item,
          ),
        };
        return route.fulfill({ json: state });
      }
      throw new Error("Unexpected fixture mutation");
    }
    if (url.pathname.startsWith("/api/")) return route.fulfill({ json: {} });
    return route.fulfill({
      contentType: "text/html",
      body: '<!doctype html><div id="root"></div>',
    });
  });
  await page.goto("https://fixture.invalid/");
  await page.addStyleTag({ content: css.css });
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  const body = page.locator('[contenteditable="true"]');
  const tabA = page.getByRole("tab", { name: /draft1/ });
  const tabB = page.getByRole("tab", { name: /draft2/ });
  const save = page.getByRole("button", {
    name: "Save this version",
    exact: true,
  });
  await expect(tabA).toHaveAttribute("aria-selected", "true");
  await expect(body).toHaveText("A original");
  await body.fill("A captured");
  await save.click();
  await expect.poll(() => saveStarted).toBe(true);
  await expect(
    page.getByRole("status").filter({ hasText: "Saving…" }),
  ).toBeVisible();
  await tabB.click();
  await expect(body).toHaveText("B original");
  await expect(
    page.getByRole("status").filter({ hasText: "Saving…" }),
  ).toHaveCount(0);
  await body.fill("B local");
  await tabA.click();
  await expect(body).toHaveText("A captured");
  releaseSave();
  await expect(save).toBeDisabled();
  await expect(
    page.getByRole("status").filter({ hasText: "Saved" }),
  ).toBeVisible();
  assert.equal(state.versions[1].description, "B original");
  await tabB.click();
  await expect(body).toHaveText("B local");
  await expect(save).toBeEnabled();
  // Conflict must retain this version's local text, and stay out of other tabs.
  failSave = true;
  await save.click();
  await expect(page.getByRole("alert")).toContainText("Version conflict");
  await expect(body).toHaveText("B local");
  await tabA.click();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(body).toHaveText("A captured");
  // A sync notification from another screen refreshes persisted current text,
  // while preserving dirty text and the conflict's original base revision.
  const previousGets = gets;
  state = {
    ...state,
    current_revision: 2,
    versions: state.versions.map((item) =>
      item.id === "a"
        ? { ...item, description: "A external", revision: 3 }
        : item,
    ),
  };
  await page.evaluate(() => window.observeRevision("external-2"));
  await expect.poll(() => gets).toBeGreaterThan(previousGets);
  await expect(page.locator("#current-description")).toHaveText("A external");
  await expect(body).toHaveText("A external");
  await tabB.click();
  await expect(body).toHaveText("B local");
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
  // Another screen created a version that this screen has never observed.
  state = {
    ...state,
    versions: [
      ...state.versions,
      {
        id: "unobserved",
        issue_id: "issue",
        name: "Other screen",
        description: "Other draft",
        revision: 1,
      },
    ],
  };
  await page
    .getByRole("textbox", { name: "New version name", exact: true })
    .fill("My new version");
  await page
    .getByRole("button", { name: "Create an empty version", exact: true })
    .click();
  await expect(
    page.getByRole("tab", { name: "My new version", exact: true }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(
    page.getByRole("tab", { name: "Other screen", exact: true }),
  ).toHaveAttribute("aria-selected", "false");
  await expect(body).toHaveText("");
  // Renaming an unchanged body must omit the compatibility body write,
  // preserving even an existing empty string rather than replacing it with null.
  failSave = false;
  autoRelease = true;
  const previousBodies = state.versions.map((item) => [
    item.id,
    item.description,
  ]);
  await page
    .getByRole("textbox", { name: "Version name", exact: true })
    .fill("Renamed empty");
  await save.click();
  await expect(
    page.getByRole("tab", { name: "Renamed empty", exact: true }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(save).toBeDisabled();
  await expect
    .poll(() => state.versions.find((item) => item.id === "c")?.name)
    .toBe("Renamed empty");
  assert.equal(Object.hasOwn(lastPatch, "description"), false);
  assert.deepEqual(
    state.versions.map((item) => [item.id, item.description]),
    previousBodies,
  );
  await tabB.click();
  await expect(body).toHaveText("B local");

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
  state.versions[0].description = diagramBody;
  state.versions[1].description = alternative;
  note.body = fence(sequence);
  addition.content = alternative;
  await page.setViewportSize({ width: 390, height: 844 });
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.reload();
  await page.addStyleTag({ content: css.css });
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  await expect(page.locator("#current-description")).toHaveText(diagramBody);
  await page.evaluate(() => window.setMermaid(true));
  const issue = page.getByRole("region", { name: "Issue description" });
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
    .click();
  assert.equal(
    await page.evaluate(() => navigator.clipboard.readText()),
    diagramBody,
  );
  await tabB.click();
  await expect(diagrams).toHaveCount(1);
  await expect(diagrams.first()).toContainText("Step24");
  await tabA.click();
  await expect(diagrams).toHaveCount(2);
  const editToggle = page.getByRole("button", { name: "Toggle Issue editing" });
  await editToggle.click();
  const code = body.locator("code[data-language=mermaid]").first();
  await expect(code).toBeVisible();
  assert.equal(await diagrams.count(), 0);
  await code.click();
  await page.keyboard.press("Control+End");
  await page.keyboard.insertText(" Updated.");
  await save.click();
  const edited = diagramBody.replace(
    "after the diagrams.",
    "after the diagrams. Updated.",
  );
  await expect.poll(() => state.versions[0].description).toBe(edited);
  await editToggle.click();
  await expect(diagrams).toHaveCount(2);
  await editToggle.click();
  await expect(code).toBeVisible();
  await expect(body).toContainText("Updated.");
  await editToggle.click();
  await page
    .getByRole("textbox", { name: "New version name", exact: true })
    .fill("Diagram copy");
  await page
    .getByRole("button", { name: "Copy the saved version", exact: true })
    .click();
  await expect(page.getByRole("tab", { name: "Diagram copy" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  assert.equal(
    state.versions.find((item) => item.id === "copy").description,
    edited,
  );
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
    "PASS: delayed save, tab isolation, conflict retention, external revision refresh, exact created version selection, name-only body preservation; production editor, light/dark mobile screenshots",
  );
  console.log(
    "PASS: Issue version and Design Note diagrams, Wiki preview, exact Markdown copy and saves, light/dark, narrow width, syntax fallback, default-off and imported inert display",
  );
} finally {
  await browser.close();
}
