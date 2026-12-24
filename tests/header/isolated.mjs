// Real isolated backend + SQLite + built workspace frontend, with browser egress blocked.
// Build server, agent-process-host and local-web before running.
import { chromium, expect } from "@playwright/test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createWriteStream } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { once } from "node:events";
import path from "node:path";

const root = process.cwd();
const output = path.resolve(
  process.env.LVK_HEADER_EVIDENCE || ".build/header-validation",
);
await mkdir(path.join(output, "screenshots"), { recursive: true });
const instance = await mkdtemp(path.join(output, "instance-"));
const env = {
  ...process.env,
  LVK_INSTANCE_DIR: instance,
  HOST: "127.0.0.1",
  BACKEND_PORT: "0",
  PREVIEW_PROXY_PORT: "0",
  LVK_ACCESS_DEPLOYMENT: "local",
  LVK_AUTH_MODE: "local",
  DISABLE_WORKTREE_CLEANUP: "1",
  RUST_LOG: "warn",
};
for (const key of [
  "LVK_PUBLIC_URL",
  "LVK_MCP_CONFIG",
  "VIBE_BACKEND_URL",
  "VK_ALLOWED_ORIGINS",
])
  delete env[key];
const children = [];
function start(binary, args = [], extra = {}) {
  const child = spawn(path.join(root, "target/debug", binary), args, {
    cwd: root,
    // Own a process group so backend capability-probe children are cleaned up too.
    detached: true,
    env: { ...env, ...extra },
    stdio: ["pipe", "pipe", "pipe"],
  });
  children.push(child);
  child.stderr.pipe(
    createWriteStream(path.join(output, `${binary}.stderr.log`)),
  );
  return child;
}
function signalGroup(child, signal) {
  try {
    process.kill(-child.pid, signal);
  } catch (error) {
    if (error.code !== "ESRCH") throw error;
  }
}
async function stop(child) {
  signalGroup(child, "SIGTERM");
  if (child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  const timer = setTimeout(() => signalGroup(child, "SIGKILL"), 10000);
  await exited;
  clearTimeout(timer);
}

let browser;
let page;
let base;
async function api(url, method = "GET", body, expected = 200) {
  const response = await fetch(base + url, {
    method,
    headers: { "content-type": "application/json", "x-lvk-csrf": "local" },
    body: body === undefined ? undefined : JSON.stringify(body),
    redirect: "error",
  });
  const result = await response.json();
  assert.equal(
    response.status,
    expected,
    `${method} ${url}: ${JSON.stringify(result)}`,
  );
  if (expected === 200)
    assert.notEqual(result.success, false, JSON.stringify(result));
  return result;
}
try {
  const server = start("server");
  server.stdout.pipe(createWriteStream(path.join(output, "server.stdout.log")));
  for (let i = 0; i < 240; i++) {
    assert.equal(server.exitCode, null, "isolated server exited");
    try {
      const ports = JSON.parse(
        await readFile(path.join(instance, "ports/vibe-kanban.port"), "utf8"),
      );
      base = `http://127.0.0.1:${ports.main_port}`;
      if ((await fetch(base + "/api/info")).ok) break;
    } catch {}
    await new Promise((r) => setTimeout(r, 500));
  }
  assert.ok(base, "server did not start");
  const { config, revision: configRevision } = (await api("/api/info")).data;
  await api("/api/config", "PUT", {
    expected_revision: configRevision,
    config: {
      ...config,
      language: "EN",
      theme: "DARK",
      disclaimer_acknowledged: true,
      onboarding_acknowledged: true,
    },
  });
  const project = (
    await api("/api/local/v1/projects", "POST", {
      key: "LOCAL",
      name: "Header regression",
      color: "#6366f1",
    })
  ).data.id;
  const workspace = (
    await api("/api/workspaces", "POST", { name: "Header workspace" })
  ).data.id;
  browser = await chromium.launch({
    headless: true,
    args: ["--no-sandbox"],
    ...(process.env.LVK_CHROMIUM_EXECUTABLE
      ? { executablePath: process.env.LVK_CHROMIUM_EXECUTABLE }
      : {}),
  });
  const results = [];
  const unexpectedRequests = [];
  async function isolatedContext(options) {
    const context = await browser.newContext({
      ...options,
      serviceWorkers: "block",
    });
    await context.route("**/*", (route) => {
      const url = new URL(route.request().url());
      if (url.origin === base && url.pathname !== "/api/releases") {
        return route.continue();
      }
      unexpectedRequests.push(url.href);
      return route.abort();
    });
    return context;
  }

  assert.equal((await fetch(base + "/api/releases")).status, 404);
  for (const theme of ["DARK", "LIGHT"]) {
    const { config: current, revision: currentRevision } = (
      await api("/api/info")
    ).data;
    await api("/api/config", "PUT", {
      expected_revision: currentRevision,
      config: { ...current, theme },
    });
    const context = await isolatedContext({
      viewport: { width: 1440, height: 900 },
    });
    page = await context.newPage();
    page.setDefaultTimeout(15000);
    await page.goto(`${base}/projects/${project}`);
    const github = page.getByRole("link", {
      name: "Star on GitHub",
      exact: true,
    });
    await expect(github).toHaveAttribute(
      "href",
      "https://github.com/nagisasaka/lucky-vibe-kanban",
    );
    await expect(github.locator("span")).toHaveCount(0);
    const loaded = await page.evaluate(async () => {
      const fonts = [
        ['italic 650 16px "IBM Plex Sans Variable"', "Español Français Привет"],
        ['italic 600 16px "IBM Plex Mono"', "Příliš"],
        ['500 16px "Noto Emoji Variable"', "🐇"],
        ["500 16px Roboto", "English"],
      ];
      return Promise.all(
        fonts.map(
          async ([font, text]) =>
            (await document.fonts.load(font, text)).length,
        ),
      );
    });
    assert.ok(
      loaded.every((count) => count > 0),
      `Missing local fonts: ${loaded}`,
    );
    for (const route of [`/projects/${project}`, `/workspaces/${workspace}`]) {
      await page.goto(base + route);
      await expect(github).toBeVisible();
      await expect(
        page.getByRole("button", { name: "Give Feedback", exact: true }),
      ).toHaveCount(0);
      await expect(
        page.locator('a[href*="discord"], a[href*="BloopAI/vibe-kanban"]'),
      ).toHaveCount(0);
      await expect(page.getByText("Local", { exact: true })).toHaveCount(0);
    }
    await page.locator('button[aria-label="Header regression"]').click();
    await expect(page).toHaveURL(new RegExp(`/projects/${project}`));
    await page
      .getByRole("button", { name: "Local workspaces", exact: true })
      .click();
    await expect(page).toHaveURL(/\/workspaces/);
    await expect(
      page.getByLabel("Create project", { exact: true }),
    ).toBeVisible();
    if (theme === "DARK") {
      await page
        .getByRole("button", { name: "Open Command Bar", exact: true })
        .click();
      await expect(page.getByRole("dialog")).toBeVisible();
      await expect(
        page.getByText("Give Feedback", { exact: true }),
      ).toHaveCount(0);
      await page.keyboard.press("Escape");
    }
    await page.screenshot({
      animations: "disabled",
      path: path.join(output, `screenshots/${theme.toLowerCase()}.png`),
    });
    results.push({
      scenario: theme,
      loadedFontFaces: loaded,
      navigation: "passed",
      removedControls: "absent",
    });
    await context.close();
  }
  const mobileContext = await isolatedContext({
    viewport: { width: 390, height: 844 },
    isMobile: true,
  });
  page = await mobileContext.newPage();
  page.setDefaultTimeout(15000);
  await page.goto(`${base}/projects/${project}`);
  await page.getByRole("button", { name: "Open menu", exact: true }).click();
  await expect(page.getByText("Local", { exact: true })).toHaveCount(0);
  await expect(page.getByText("Give Feedback", { exact: true })).toHaveCount(0);
  await expect(page.locator('a[href*="discord"]')).toHaveCount(0);
  await page.getByRole("button", { name: "Workspaces", exact: true }).click();
  // The fresh instance may redirect the workspace entry to its create screen.
  await expect(page).toHaveURL(/\/workspaces(?:\/create)?$/);
  // Test the return menu on the existing workspace, outside the automatic create dialog.
  await page.goto(`${base}/workspaces/${workspace}`);
  await page.getByRole("button", { name: "Projects", exact: true }).click();
  await page
    .getByRole("button", { name: "Header regression", exact: true })
    .click();
  await expect(page).toHaveURL(new RegExp(`/projects/${project}(?:/board)?$`));
  await page.screenshot({
    animations: "disabled",
    path: path.join(output, "screenshots/mobile.png"),
  });
  await mobileContext.close();
  results.push({
    scenario: "mobile navigation",
    viewport: "390x844",
    navigation: "passed",
  });
  const { config: currentConfig, revision: currentConfigRevision } = (
    await api("/api/info")
  ).data;
  await api("/api/config", "PUT", {
    expected_revision: currentConfigRevision,
    config: {
      ...currentConfig,
      onboarding_acknowledged: false,
    },
  });
  const onboardingContext = await isolatedContext();
  page = await onboardingContext.newPage();
  page.setDefaultTimeout(15000);
  await page.goto(base + "/onboarding");
  // ConfigProvider bypasses onboarding; RootRedirectPage selects the only project.
  await expect(page).toHaveURL(new RegExp(`/projects/${project}(?:/board)?$`));
  await expect(
    page.getByRole("link", { name: "Star on GitHub", exact: true }),
  ).toHaveAttribute("href", "https://github.com/nagisasaka/lucky-vibe-kanban");
  await onboardingContext.close();
  results.push({
    scenario: "local onboarding bypass",
    result:
      "redirected to the first project; landing component is not reachable in local mode",
  });
  assert.deepEqual(unexpectedRequests, []);
  await writeFile(
    path.join(output, "results.json"),
    JSON.stringify(
      { backend: "real isolated SQLite/server", unexpectedRequests, results },
      null,
      2,
    ),
  );
  console.log(JSON.stringify(results, null, 2));
} catch (error) {
  if (page && !page.isClosed()) {
    await page
      .screenshot({ path: path.join(output, "screenshots/failure.png") })
      .catch(() => {});
    await writeFile(
      path.join(output, "failure.html"),
      await page.content(),
    ).catch(() => {});
  }
  throw error;
} finally {
  await browser?.close();
  for (const child of children.reverse()) await stop(child);
  await rm(instance, { recursive: true, force: true });
  await writeFile(
    path.join(output, "cleanup.json"),
    JSON.stringify(
      {
        browserClosed: true,
        servers: children.map((child) => ({
          pid: child.pid,
          exitCode: child.exitCode,
          signal: child.signalCode,
        })),
        instanceRemoved: instance,
      },
      null,
      2,
    ),
  );
}
