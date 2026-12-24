// The phase3.mjs fixture owns the disposable Main, Worker and Workspace.
// All UI requests go to that Main. No response mocking or seeded browser state.
import assert from "node:assert/strict";
import { chromium, expect } from "@playwright/test";

export async function verifyWorkspace({
  base,
  api,
  workspace,
  session,
  worker,
}) {
  const browser = await chromium.launch({ headless: true });
  try {
    const page = await browser.newPage({
      viewport: { width: 1440, height: 940 },
      locale: "en-US",
    });
    page.setDefaultTimeout(30_000);
    await page.route(
      (url) => url.origin !== base,
      (route) => route.abort(),
    );
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const location = "/workspaces/" + workspace + "/execution-host";
    const before = await api(location);
    assert.equal(before.execution_host_id, worker);
    assert.equal(before.connected, true);
    assert.ok(before.last_synced_at);
    await page.goto(
      base + "/workspaces/" + workspace + "?session_id=" + session,
    );
    const summary = page.locator("summary").filter({ hasText: "Worker A" });
    await expect(summary).toContainText("Connected", { timeout: 30_000 });
    await expect(summary).toContainText("Last sync");
    await summary.click();
    const controls = summary.locator("..");
    await expect(
      controls.getByRole("combobox").locator("option[value=main]"),
    ).toHaveCount(1);
    await expect(controls.getByRole("button", { name: "Recover" })).toHaveCount(
      0,
    );
    const updated = page.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === "/api" + location &&
        response.request().method() === "POST",
    );
    await controls.getByRole("button", { name: "Sync now" }).click();
    const response = await updated;
    assert.deepEqual(response.request().postDataJSON(), {
      action: "sync",
      generation: before.generation,
    });
    assert.equal(response.status(), 200);
    await expect
      .poll(async () => (await api(location)).last_synced_at)
      .not.toBe(before.last_synced_at);
    await summary.click();
    const row = (path) =>
      page
        .locator(`button[data-workspace-file-path="${path}"]`)
        .filter({ visible: true });
    const entry = row("alpha/result.txt");
    if (!(await page.getByPlaceholder("Search files").isVisible())) {
      await page
        .getByRole("button", { name: /^(Show|Toggle) Files Panel$/i })
        .first()
        .click();
    }
    await expect(row("alpha")).toHaveAttribute("aria-expanded", "false");
    await page.getByPlaceholder("Search files").fill("result.txt");
    await expect(entry).toBeVisible({ timeout: 15_000 });
    await entry.click();
    const raw = page.getByRole("link", { name: "Open raw file" }).first();
    await expect(raw).toBeVisible({ timeout: 15_000 });
    await expect(
      page.getByText("from Worker", { exact: true }).first(),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: /^Open in (external )?editor$/i }),
    ).toHaveCount(0);
    const url = new URL(await raw.getAttribute("href"), base);
    assert.equal(url.origin, base);
    assert.equal(url.pathname, `/api/workspaces/${workspace}/files/raw`);
    assert.equal(url.searchParams.has("repo_id"), false);
    assert.equal(url.searchParams.get("path"), "alpha/result.txt");
    const bytes = await page.request.get(url.href);
    assert.equal(bytes.status(), 200);
    assert.equal((await bytes.text()).trim(), "from Worker");
    await page.getByPlaceholder("Search files").fill("");
    await row(".lvk").click();
    await row(".lvk/local").click();
    await row(".lvk/local/note").click();
    await expect(
      page.getByText("local content", { exact: true }).first(),
    ).toBeVisible();
    const noteUrl = new URL(await raw.getAttribute("href"), base);
    assert.equal(noteUrl.searchParams.get("path"), ".lvk/local/note");
    assert.equal(
      await (await page.request.get(noteUrl.href)).text(),
      "local content",
    );
    await expect(
      page.getByRole("button", { name: /^Open (in )?(external )?editor$/i }),
    ).toHaveCount(0);
    assert.deepEqual(errors, []);
    console.log(
      "Workspace browser passed: Worker assignment, manual sync, public tree, preview and download.",
    );
  } finally {
    await browser.close();
  }
}

// Keep the Git and filesystem assertions in phase3.mjs. The browser supplies
// exactly the transition a human would request, then checks the new selection.
export async function verifyMove({
  base,
  api,
  workspace,
  destination,
  rescue = false,
}) {
  const location = "/workspaces/" + workspace + "/execution-host";
  const sessions = "/sessions?workspace_id=" + workspace;
  const before = await api(location);
  const prior = (await api(sessions)).map((item) => item.id);
  const hosts = (await api("/execution-hosts")).hosts;
  const display = (id) =>
    id === "main"
      ? "Main"
      : hosts.find((h) => h.execution_host_id === id).display_name;
  const browser = await chromium.launch({ headless: true });
  try {
    const page = await browser.newPage({
      viewport: { width: 1440, height: 940 },
      locale: "en-US",
    });
    page.setDefaultTimeout(30_000);
    await page.route(
      (url) => url.origin !== base,
      (route) => route.abort(),
    );
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto(base + "/workspaces/" + workspace);
    const summary = page.locator("summary").filter({ hasText: "Run on" });
    await expect(summary).toContainText(display(before.execution_host_id), {
      timeout: 30_000,
    });
    await summary.click();
    const controls = summary.locator("..");
    const submit = controls.getByRole("button", {
      name: "Move",
      exact: true,
    });
    await expect(submit).toBeDisabled();
    await controls.getByRole("combobox").selectOption(destination);
    await expect(submit).toBeEnabled();
    if (rescue) {
      await expect(summary).toContainText("Offline");
      await expect(controls).toContainText("Unsynced changes may be lost");
      await expect(
        controls.getByRole("button", { name: "Sync now" }),
      ).toHaveCount(0);
      await expect(
        page.locator("[data-chatbox-container] [inert]").first(),
      ).toBeAttached();
      page.once("dialog", (dialog) => dialog.dismiss());
      await submit.click();
      assert.equal(
        (await api(location)).execution_host_id,
        before.execution_host_id,
      );
    }
    const selected = new Set();
    page.on("request", (request) => {
      const match = new URL(request.url()).pathname.match(
        /^\/api\/sessions\/([^/]+)\/queue$/,
      );
      if (match && request.method() === "GET") selected.add(match[1]);
    });
    const confirmation = page.waitForEvent("dialog");
    const result = page.waitForResponse(
      (res) =>
        new URL(res.url()).pathname === "/api" + location &&
        res.request().method() === "POST",
      { timeout: 90_000 },
    );
    const clicked = submit.click();
    const dialog = await confirmation;
    assert.equal(dialog.type(), "confirm");
    const text = dialog.message();
    await dialog.accept();
    await clicked;
    const response = await result;
    assert.match(
      text,
      rescue ? /Unsynced changes may be lost/ : /Ignored untracked files/,
    );
    assert.deepEqual(response.request().postDataJSON(), {
      action: "relocate",
      generation: before.generation,
      execution_host_id: destination,
      ...(rescue ? { confirm_loss: true } : {}),
    });
    assert.equal(response.status(), 200, await response.text());
    await expect(summary).toContainText(display(destination), {
      timeout: 15_000,
    });
    const after = await api(location);
    assert.equal(after.execution_host_id, destination);
    assert.equal(after.connected, true);
    const created = (await api(sessions)).filter(
      (item) => !prior.includes(item.id),
    );
    assert.equal(created.length, 1);
    // The chat composer polls the selected Session's queue. A blank draft
    // would create an additional Session on submit.
    await expect
      .poll(() => selected.has(created[0].id), { timeout: 15_000 })
      .toBe(true);
    assert.deepEqual(errors, []);
    console.log(
      "Workspace browser passed:",
      rescue ? "rescue" : "move",
      display(before.execution_host_id),
      "to",
      display(destination),
    );
  } finally {
    await browser.close();
  }
}

// Exercise the unlinked Create flow only against the disposable CLI fixture.
export async function verifyCreate({
  base,
  api,
  worker,
  repo,
  duringPlacement,
}) {
  const browser = await chromium.launch({ headless: true });
  try {
    const page = await browser.newPage({
      viewport: { width: 1440, height: 940 },
      locale: "en-US",
    });
    page.setDefaultTimeout(30_000);
    await page.route(
      (url) => url.origin !== base,
      (route) => route.abort(),
    );
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto(base + "/workspaces/create");
    const dialog = page
      .getByRole("dialog")
      .filter({ hasText: "Create a new Workspace" });
    await expect(dialog).toBeVisible({ timeout: 30_000 });
    const first = dialog.getByRole("checkbox", {
      name: repo.display_name || repo.name,
      exact: true,
    });
    await first.check();
    await dialog
      .getByRole("button", { name: "Use this workspace", exact: true })
      .click();
    const hosts = page.getByRole("combobox", { name: "Run on" });
    await expect(hosts).toHaveValue("main");
    await hosts.selectOption(worker);
    await expect(hosts).toHaveValue(worker);
    const editor = page.locator('[contenteditable="true"]:visible').first();
    await editor.click();
    await page.keyboard.insertText("FIXTURE_COMMAND");
    const create = page.getByRole("button", { name: "Create", exact: true });
    await expect(create).toBeEnabled({ timeout: 20_000 });
    if (duringPlacement) {
      await create.click();
      await duringPlacement;
      // Closing Chromium while the first snapshot is in flight drops
      // the actual UI connection. The fixture will release it afterwards.
      return;
    }
    const incoming = page.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === "/api/workspaces/start" &&
        response.request().method() === "POST",
      { timeout: 60_000 },
    );
    await create.click();
    const response = await incoming;
    const payload = response.request().postDataJSON();
    assert.equal(payload.execution_host_id, worker);
    assert.ok(payload.repos.some((item) => item.repo_id === repo.id));
    assert.equal(response.status(), 200, await response.text());
    const { workspace, agent_run } = (await response.json()).data;
    assert.equal(workspace.container_ref, null);
    const location = await api(
      "/workspaces/" + workspace.id + "/execution-host",
    );
    assert.equal(location.execution_host_id, worker);
    await expect(
      page.locator("summary").filter({ hasText: "Worker B" }),
    ).toContainText("Connected", { timeout: 15_000 });
    // End the fixture process before the caller tears down its temporary Main.
    const run = "/agent-runs/" + agent_run.agent_run_id;
    const done = [
      "cancelled",
      "succeeded",
      "failed",
      "crashed",
      "audit_failed",
    ];
    if (!done.includes((await api(run)).status)) {
      await api(run + "/cancel", "POST", {
        command_id: crypto.randomUUID(),
        correlation_id: crypto.randomUUID(),
        idempotency_key: crypto.randomUUID(),
        created_at: new Date().toISOString(),
        reason: "isolated browser test",
      });
    }
    await expect
      .poll(async () => (await api(run)).status, { timeout: 45_000 })
      .toMatch(/^(cancelled|succeeded)$/);
    assert.deepEqual(errors, []);
    console.log(
      "Workspace browser passed: Create selected Worker, launched and settled a fixture Agent.",
    );
  } finally {
    await browser.close();
  }
}

export async function disconnectDuringRestore(base, workspace, started) {
  const browser = await chromium.launch({ headless: true });
  try {
    const page = await browser.newPage({ locale: "en-US" });
    await page.route(
      (url) => url.origin !== base,
      (route) => route.abort(),
    );
    await page.goto(base + "/workspaces/" + workspace);
    const incoming = page.waitForRequest(
      (req) =>
        req.method() === "PUT" &&
        new URL(req.url()).pathname === "/api/workspaces/" + workspace,
    );
    await page
      .getByRole("button", { name: /^(Unarchive|Archive)$/ })
      .first()
      .click();
    assert.equal((await incoming).postDataJSON().archived, false);
    await expect.poll(started, { timeout: 20000 }).toBe(true);
  } finally {
    await browser.close();
  }
}
