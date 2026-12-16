// Real Board UI and API over a test-owned SQLite instance.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import {
  access,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout } from "node:timers/promises";
import { chromium, expect } from "@playwright/test";
import { isolatedEnvironment } from "../server/fixtures/issue-comments-env.mjs";

const root = process.cwd();
const binary = path.resolve(
  process.env.LVK_TEST_SERVER ?? "target/debug/server",
);
const workspaceLocal = path.resolve(root, "../.lvk/local");
const scratch = await access(path.dirname(workspaceLocal)).then(
  async () => {
    await mkdir(workspaceLocal, { recursive: true });
    return workspaceLocal;
  },
  () => tmpdir(),
);
const instance = await mkdtemp(path.join(scratch, "issue-version-board-"));
const env = isolatedEnvironment(process.env, instance, root);
const fixtureBin = path.join(instance, "bin");
await mkdir(fixtureBin);
for (const executable of ["codex", "claude"])
  await writeFile(path.join(fixtureBin, executable), "#!/bin/sh\nexit 1\n", {
    mode: 0o755,
  });
env.PATH = `${fixtureBin}:${env.PATH}`;
const server = spawn(binary, [], {
  cwd: root,
  env,
  stdio: ["ignore", "ignore", "pipe"],
});
const exited = once(server, "close");
void exited.catch(() => {});
let stderr = "";
server.stderr.on("data", (chunk) => {
  stderr = (stderr + chunk).slice(-8000);
});
let base, browser, page;

async function api(endpoint, method = "GET", input, headers) {
  const response = await fetch(base + endpoint, {
    method,
    redirect: "error",
    headers: {
      "content-type": "application/json",
      "x-lvk-csrf": "local",
      ...headers,
    },
    body: input === undefined ? undefined : JSON.stringify(input),
  });
  const data = await response.json();
  assert.equal(response.status, 200, `${endpoint}: ${JSON.stringify(data)}`);
  assert.notEqual(data.success, false);
  return data;
}

try {
  await Promise.race([
    exited.then(() => assert.fail("The isolated server exited during startup")),
    expect
      .poll(
        async () => {
          try {
            const ports = JSON.parse(
              await readFile(
                path.join(instance, "ports/vibe-kanban.port"),
                "utf8",
              ),
            );
            base = `http://127.0.0.1:${ports.main_port}`;
            return (await fetch(base + "/api/info")).ok;
          } catch {
            return false;
          }
        },
        { timeout: 60_000 },
      )
      .toBe(true),
  ]);
  const info = (await api("/api/info")).data;
  console.log("Isolated server build:", info.build_info);
  await api("/api/config", "PUT", {
    ...info.config,
    language: "EN",
    theme: "DARK",
    disclaimer_acknowledged: true,
    onboarding_acknowledged: true,
    remote_onboarding_acknowledged: true,
    showcases: { seen_features: ["workspaces-guide"] },
  });
  const projectId = (
    await api("/api/local/v1/projects", "POST", {
      name: "Issue acceptance fixture",
      key: "ACCEPT",
      color: "#6366f1",
    })
  ).data.id;

  const projectUrl = `${base}/projects/${projectId}`;
  browser = await chromium.launch({ headless: true, args: ["--no-sandbox"] });
  const context = await browser.newContext({
    viewport: { width: 1440, height: 1000 },
  });
  page = await context.newPage();
  const peer = await context.newPage();
  for (const tab of [page, peer]) {
    tab.setDefaultTimeout(20_000);
    tab.setDefaultNavigationTimeout(90_000);
  }

  async function createIssue(title, criteria) {
    await page.goto(projectUrl);
    await expect(page.locator("[data-kanban-column]").first()).toBeVisible({
      timeout: 90_000,
    });
    await page.getByRole("button", { name: /^new issue$/i }).click();
    await page.getByPlaceholder("Issue Title...").fill(title);
    const criteriaField = page.getByRole("region", {
      name: "Acceptance criteria",
    });
    await expect(criteriaField).toBeVisible();
    await expect(
      page.getByRole("region", { name: "Acceptance result" }),
    ).toHaveCount(0);
    if (criteria) await criteriaField.getByRole("textbox").fill(criteria);
    const [response] = await Promise.all([
      page.waitForResponse(
        (r) =>
          r.url().endsWith("/api/local/v1/issues") &&
          r.request().method() === "POST",
      ),
      page.getByRole("button", { name: "Create Issue", exact: true }).click(),
    ]);
    assert.equal(response.status(), 200, await response.text());
    return (await response.json()).data;
  }
  async function version(issueId) {
    const uri = `/api/local/v1/issues/${issueId}/versions`;
    const state = await api(uri);
    return api(`${uri}/${state.current_version_id}`);
  }
  function section(tab, label) {
    return tab.getByRole("region", { name: label, exact: true });
  }

  const titleOnly = await createIssue("Title only");
  const blank = await version(titleOnly.id);
  assert.equal(blank.description, null);
  assert.equal(blank.acceptance_criteria, null);
  assert.equal(blank.acceptance_result, null);

  const withCriteria = await createIssue(
    "With criteria",
    "Observe the outcome",
  );
  await expect(section(page, "Acceptance criteria")).toContainText(
    "Observe the outcome",
  );
  const baseline = await version(withCriteria.id);
  assert.equal(baseline.acceptance_criteria, "Observe the outcome");
  await peer.goto(`${projectUrl}/issues/${withCriteria.id}`);
  const peerResult = section(peer, "Acceptance result");
  if (!(await peerResult.getByRole("textbox").count())) {
    await peerResult.getByRole("button", { name: "Undo", exact: true }).click();
  }
  await peerResult.getByRole("textbox").click();
  await peerResult.getByRole("textbox").fill("Peer review evidence");
  await peerResult.getByRole("textbox").evaluate((editor) => editor.blur());
  await expect
    .poll(async () => (await version(withCriteria.id)).acceptance_result)
    .toBe("Peer review evidence");
  const afterResult = await version(withCriteria.id);
  assert.equal(afterResult.revision, baseline.revision);
  assert.ok(afterResult.acceptance_result_updated_at);
  await page.reload();
  await expect(section(page, "Acceptance result")).toContainText(
    "Peer review evidence",
  );
  const currentCriteria = section(page, "Acceptance criteria");
  if (!(await currentCriteria.getByRole("textbox").count())) {
    await currentCriteria.getByRole("button", { name: "Undo", exact: true }).click();
  }
  await currentCriteria.getByRole("textbox").click();
  await currentCriteria.getByRole("textbox").fill("Verify a second criterion");
  await currentCriteria
    .getByRole("textbox")
    .evaluate((editor) => editor.blur());
  await expect
    .poll(async () => (await version(withCriteria.id)).acceptance_criteria)
    .toBe("Verify a second criterion");
  const afterCriteria = await version(withCriteria.id);
  assert.equal(afterCriteria.acceptance_result, afterResult.acceptance_result);
  assert.equal(
    afterCriteria.acceptance_result_updated_at,
    afterResult.acceptance_result_updated_at,
  );
  const internalToken = (
    await readFile(path.join(instance, "data/access-internal.token"), "utf8")
  ).trim();
  const native = async (name, input) => {
    const reply = await api(
      "/api/mcp/native",
      "POST",
      {
        jsonrpc: "2.0",
        id: 1,
        method: "tools/call",
        params: { name, arguments: { project_id: projectId, ...input } },
      },
      {
        Accept: "application/json, text/event-stream",
        "MCP-Protocol-Version": "2025-03-26",
        "X-LVK-Internal-Token": internalToken,
      },
    );
    assert.ok(!reply.error, JSON.stringify(reply.error));
    return reply.result.structuredContent;
  };

  const fromNative = await native("create_issue", {
    request_id: crypto.randomUUID(),
    status_id: titleOnly.status_id,
    title: "Stdio title only",
  });
  assert.equal(fromNative.status, "succeeded");
  assert.match(fromNative.result.simple_id, /^ACCEPT-\d+$/);
  assert.equal((await version(fromNative.result.issue_id)).description, null);

  const cjkSource = "これは**「重要」**です";
  const cjk = await native("create_issue", {
    request_id: crypto.randomUUID(),
    status_id: titleOnly.status_id,
    title: "Markdown keyword fixture",
    acceptance_criteria: cjkSource,
  });
  assert.equal(cjk.status, "succeeded");
  await peer.goto(`${projectUrl}/issues/${cjk.result.issue_id}`);
  const cjkCriteria = section(peer, "Acceptance criteria");
  await expect(cjkCriteria.locator("strong")).toHaveText("「重要」");
  await cjkCriteria.getByRole("button", { name: "Undo", exact: true }).click();
  const cjkEditor = cjkCriteria.getByRole("textbox");
  await cjkEditor.press("End");
  await peer.keyboard.insertText("。追記");
  await cjkEditor.evaluate((editor) => editor.blur());
  await expect
    .poll(async () => (await version(cjk.result.issue_id)).acceptance_criteria)
    .toBe(cjkSource + "。追記");
  const cjkMatches = await native("search_issues", {
    mode: "keyword",
    keywords: ["これは", "追記"],
  });
  assert.ok(cjkMatches.items.some((item) => item.id === cjk.result.issue_id));
  console.log("PASS: real Board edit preserves CJK formatting and both terms remain searchable");

  const issueInput = { issue_id: withCriteria.id };
  const spec = await native("get_issue", {
    issue_id: withCriteria.simple_id.toLowerCase(),
  });
  assert.equal(spec.id, withCriteria.id);
  assert.ok(spec.status_name);
  assert.equal(spec.description_page, "");
  assert.equal(spec.acceptance_criteria_page, "Verify a second criterion");
  assert.equal(Object.hasOwn(spec, "acceptance_result_page"), false);

  const resultArgs = { ...issueInput, section: "acceptance_result", limit: 4 };
  const firstPage = await native("get_issue", resultArgs);
  assert.equal(firstPage.acceptance_result_page, "Peer");
  const continuation = {
    ...resultArgs,
    offset: firstPage.next_offset,
    expected_revision: firstPage.page_revision,
    expected_acceptance_result_updated_at:
      firstPage.acceptance_result_updated_at,
  };
  const secondPage = await native("get_issue", continuation);
  assert.equal(secondPage.acceptance_result_page, " rev");
  const updated = await native("set_issue_acceptance_result", {
    ...issueInput,
    request_id: crypto.randomUUID(),
    edit_token: firstPage.edit_token,
    acceptance_result: "MCP review evidence",
  });
  assert.equal(updated.status, "succeeded");
  const conflict = await native("get_issue", continuation);
  assert.equal(conflict.error.category, "conflict");
  const description = "Check the approval workflow.";
  const body = await native("update_issue", {
    ...issueInput,
    request_id: crypto.randomUUID(),
    edit_token: spec.edit_token,
    description,
  });
  assert.equal(body.status, "succeeded");
  await page.reload();
  await expect(section(page, "Acceptance result")).toContainText(
    "MCP review evidence",
  );

  const metadata = await native("list_issue_versions", issueInput);
  const full = await native("list_issue_versions", {
    ...issueInput,
    include_description: true,
  });
  assert.equal(metadata.current_version_id, full.current_version_id);
  assert.equal(Object.hasOwn(metadata.versions[0], "description"), false);
  assert.equal(Object.hasOwn(full.versions[0], "description"), true);
  assert.equal(Object.hasOwn(full.versions[0], "acceptance_result"), false);
  const [cloneResponse] = await Promise.all([
    page.waitForResponse(
      (response) =>
        response.url().endsWith(`/issues/${withCriteria.id}/versions`) &&
        response.request().method() === "POST",
    ),
    page
      .getByRole("button", { name: "Copy the saved version", exact: true })
      .click(),
  ]);
  assert.equal(cloneResponse.status(), 200, await cloneResponse.text());
  const cloned = await cloneResponse.json();
  assert.equal(cloned.created_version_id, cloned.current_version_id);
  await expect(page.getByRole("tab", { name: /^v2/ })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  const adopted = await version(withCriteria.id);
  assert.equal(adopted.version_number, 2);
  assert.equal(adopted.acceptance_criteria, "Verify a second criterion");
  assert.equal(adopted.acceptance_result, null);
  const replayed = await api(
    `/api/local/v1/issues/${withCriteria.id}/versions`,
    "POST",
    cloneResponse.request().postDataJSON(),
  );
  assert.equal(replayed.created_version_id, cloned.created_version_id);
  assert.equal(replayed.versions.length, 2);
  const old = await api(
    `/api/local/v1/issues/${withCriteria.id}/versions/${afterCriteria.id}`,
  );
  assert.equal(old.acceptance_result, "MCP review evidence");
  console.log(
    "PASS: Board clone adopts v2, replays the same request, and preserves the old result",
  );
  console.log(
    "PASS: native MCP title-only, short write receipts, Issue key, specification, result CAS and pages, metadata and full version list",
  );

  console.log(
    "PASS: title-only and criteria-only additions to Board creation, version result CAS across tabs, and criteria-only save preserves result",
  );

  const unfinished = "<textarea>Existing";
  const saved = await native("get_issue", issueInput);
  const update = await native("update_issue", {
    ...issueInput,
    request_id: crypto.randomUUID(),
    edit_token: saved.edit_token,
    acceptance_criteria: unfinished,
  });
  assert.equal(update.status, "succeeded");
  await page.reload();
  const draftRegion = section(page, "Acceptance criteria");
  await draftRegion.getByRole("button", { name: "Undo", exact: true }).click();
  const editBox = draftRegion.getByRole("textbox");
  await expect(editBox.locator("pre")).toHaveText(unfinished);
  await editBox.locator("p").last().click();
  await page.keyboard.insertText("Unsaved continuation");
  await expect(draftRegion.getByRole("alert")).toBeVisible();

  const older = page.getByRole("tab", { name: /^v1/ });
  const current = page.getByRole("tab", { name: /^v2/ });
  await expect(older).toBeDisabled();
  await expect(page.getByRole("button", { name: "Copy the saved version" })).toBeDisabled();
  await page.getByPlaceholder("Issue Title...").click();
  await expect(current).toHaveAttribute("aria-selected", "true");
  await expect(editBox).toContainText("Unsaved continuation");
  await editBox.press("Escape");
  await expect(editBox).toContainText("Unsaved continuation");
  await expect(draftRegion.getByRole("alert")).toBeVisible();
  assert.equal((await version(withCriteria.id)).acceptance_criteria, unfinished);

  await editBox.press("Control+z");
  await expect(draftRegion.getByRole("alert")).toHaveCount(0);
  await expect(older).toBeEnabled();
  await older.click();
  await expect(older).toHaveAttribute("aria-selected", "true");
  await expect(draftRegion).toContainText("Verify a second criterion");
  await draftRegion.click();
  await expect(draftRegion.getByRole("textbox")).toHaveCount(0);
  await expect(draftRegion.getByRole("button", { name: "Undo" })).toHaveCount(0);
  await expect(section(page, "Acceptance result")).toContainText("MCP review evidence");
  await current.click();
  await expect(draftRegion).toContainText(unfinished);
  assert.equal((await version(withCriteria.id)).acceptance_criteria, unfinished);
  console.log("PASS: Board protects a conversion-failed draft across version tabs, blur and Escape; Undo restores switching");

  // Let an independent clone commit between sending and delivering a real result PATCH.
  const uri = `/api/local/v1/issues/${withCriteria.id}/versions`;
  const previous = await version(withCriteria.id);
  const destination = `${uri}/${previous.id}`;
  const evidence = section(page, "Acceptance result");
  await evidence.click();
  await evidence.getByRole("textbox").fill("Unsaved evidence");
  await page.route(`**${destination}`, async (route) => {
    if (route.request().method() === "PATCH") {
      await api(uri, "POST", { request_id: crypto.randomUUID(), source_version_id: old.id });
    }
    await route.continue();
  });
  const rejected = page.waitForResponse((response) =>
    response.url().endsWith(destination) && response.request().method() === "PATCH");
  await evidence.getByRole("textbox").evaluate((editor) => editor.blur());
  assert.equal((await rejected).status(), 409);
  await expect(page.getByText(/changes to v2 could not be saved/)).toBeVisible();
  await expect(page.getByRole("button", { name: "Reapply my changes" })).toHaveCount(0);
  await expect(evidence.locator("textarea[readonly]")).toHaveValue("Unsaved evidence");
  await page.screenshot({ path: "test-results/issue-versions/board-conflict.png" });
  await page.getByRole("button", { name: "Use saved version" }).click();
  await expect(page.getByRole("button", { name: "Copy the saved version" })).toBeEnabled();
  await older.click();
  await expect(page.getByRole("tab", { name: /^v3/ })).toContainText("Current");
  const versionPanel = draftRegion.locator("..");
  await expect(versionPanel.getByText(description, { exact: true })).toBeVisible();
  await expect(draftRegion).toContainText("Verify a second criterion");
  await expect(evidence).toContainText("MCP review evidence");
  await expect(versionPanel.getByRole("textbox")).toHaveCount(0);
  await expect(versionPanel.getByRole("button")).toHaveCount(1);
  await page.screenshot({ path: "test-results/issue-versions/board-history.png" });
  assert.deepEqual(await api(destination), previous);
  const latest = await version(withCriteria.id);
  assert.equal(latest.version_number, 3);
  assert.equal(latest.acceptance_result, null);
  assert.equal(latest.acceptance_criteria, old.acceptance_criteria);
  const stale = await fetch(base + uri + "/" + old.id, {
    method: "PATCH",
    headers: { "content-type": "application/json", "x-lvk-csrf": "local" },
    body: JSON.stringify({ expected_revision: old.revision, description: null, acceptance_criteria: "" }),
  });
  assert.equal(stale.status, 409);
  assert.deepEqual(await api(uri + "/" + old.id), old);
  assert.deepEqual(await version(withCriteria.id), latest);
  console.log("PASS: real Board rejects historical edits and retains late evidence until explicit discard");
} catch (error) {
  console.error(stderr);
  if (page && !page.isClosed()) {
    console.error(
      page.url(),
      await page
        .locator("body")
        .innerText({ timeout: 1000 })
        .catch(() => ""),
    );
  }
  throw error;
} finally {
  await browser?.close();
  process.chdir(root);
  if (server.exitCode === null) {
    server.kill("SIGTERM");
    const closed = await Promise.race([
      exited.then(
        () => true,
        () => true,
      ),
      setTimeout(3000, false),
    ]);
    if (!closed) server.kill("SIGKILL");
  }
  await exited.catch(() => {});
  await rm(instance, { recursive: true, force: true });
}
