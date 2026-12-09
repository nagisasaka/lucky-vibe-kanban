// Built workspace app + real isolated backend/SQLite. Only chat execution is mocked.
// Build server, agent-process-host and local-web first.
import { chromium, expect } from "@playwright/test";
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { createWriteStream } from "node:fs";
import { mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { once } from "node:events";
import path from "node:path";

const root = process.cwd();
const output = path.join(root, ".build/input-validation");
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
    env: { ...env, ...extra },
    stdio: ["pipe", "pipe", "pipe"],
  });
  children.push(child);
  child.stderr.pipe(
    createWriteStream(path.join(output, `${binary}.stderr.log`)),
  );
  return child;
}
async function stop(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill("SIGTERM");
  const timer = setTimeout(() => child.kill("SIGKILL"), 10000);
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
  console.log("Isolated app ready:", base);
  const config = (await api("/api/info")).data.config;
  await api("/api/config", "PUT", {
    ...config,
    language: "JA",
    send_message_shortcut: "ModifierEnter", // Old preference must not override chat.
    theme: "DARK",
    disclaimer_acknowledged: true,
    onboarding_acknowledged: true,
    remote_onboarding_acknowledged: true,
    showcases: { seen_features: ["workspaces-guide"] },
  });
  const workspace = (
    await api("/api/workspaces", "POST", { name: "チャット入力検証" })
  ).data.id;
  const repositoryPath = path.join(instance, "fixture-repository");
  await mkdir(repositoryPath);
  execFileSync("git", ["init", "-b", "main", repositoryPath], {
    stdio: "ignore",
  });
  execFileSync(
    "git",
    [
      "-C",
      repositoryPath,
      "-c",
      "user.name=Chat Input Test",
      "-c",
      "user.email=chat-input@example.invalid",
      "-c",
      "core.hooksPath=/dev/null",
      "commit",
      "--allow-empty",
      "-m",
      "Fixture",
    ],
    { stdio: "ignore" },
  );
  const repo = (
    await api("/api/repos", "POST", {
      path: repositoryPath,
      display_name: "Chat input fixture",
    })
  ).data.id;
  await api(`/api/workspaces/${workspace}/repos`, "POST", {
    repo_id: repo,
    target_branch: "main",
  });
  const session = (
    await api("/api/sessions", "POST", {
      workspace_id: workspace,
      executor: "CODEX",
      name: "UI検証（実行なし）",
    })
  ).data;

  browser = await chromium.launch({ headless: true, args: ["--no-sandbox"] });
  page = await browser.newPage({
    viewport: { width: 1600, height: 1000 },
    locale: "ja-JP",
  });
  page.setDefaultTimeout(20000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.goto(`${base}/workspaces/${workspace}`);
  const editor = page.locator(".markdown-editor[contenteditable]");
  await expect(editor).toBeVisible();
  const requests = [];
  let releaseChat;
  const chatGate = new Promise((resolve) => {
    releaseChat = resolve;
  });
  await page.route("**/api/sessions/*/follow-up", async (route) => {
    requests.push({
      ...route.request().postDataJSON(),
      path: new URL(route.request().url()).pathname,
    });
    await chatGate;
    await route.fulfill({
      status: 400,
      contentType: "application/json",
      body: JSON.stringify({
        success: false,
        data: null,
        message: "Controlled execution boundary: no agent started",
      }),
    });
  });
  await editor.fill("   ");
  await editor.press("Enter");
  assert.equal(requests.length, 0);
  await editor.fill("日本語確定");
  for (const detail of [{ isComposing: true, keyCode: 13 }, { keyCode: 229 }]) {
    await editor.dispatchEvent("keydown", { key: "Enter", ...detail });
    assert.equal(requests.length, 0);
  }
  await api("/api/tags", "POST", {
    tag_name: "markdown-regression",
    content: "**補完から挿入**",
  });
  await editor.fill("");
  await page.keyboard.type("@markdown-reg");
  await expect(page.getByText("@markdown-regression", { exact: true })).toBeVisible();
  await editor.press("Enter");
  await expect(editor).toHaveText("**補完から挿入**");
  assert.equal(await editor.locator("strong").count(), 0);
  assert.equal(requests.length, 0);
  await editor.fill("チャット一行目");
  await editor.press("Control+Enter");
  await page.keyboard.insertText("チャット二行目");
  assert.match(await editor.innerText(), /チャット一行目\n+チャット二行目/);
  assert.equal(requests.length, 0);
  await editor.dispatchEvent("keydown", {
    key: "Enter",
    keyCode: 13,
    repeat: true,
  });
  assert.equal(requests.length, 0);
  await editor.press("Enter");
  await expect.poll(() => requests.length).toBe(1);
  assert.equal(requests[0].path, `/api/sessions/${session.id}/follow-up`);
  assert.match(requests[0].prompt, /チャット一行目\n+チャット二行目/);
  // Typeahead stays editable while the submission guard rejects duplicate sends.
  await expect(editor).toHaveAttribute("contenteditable", "true");
  await editor.evaluate((el) => {
    for (let i = 0; i < 5; i++)
      el.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          keyCode: 13,
          bubbles: true,
        }),
      );
  });
  assert.equal(requests.length, 1);
  releaseChat();
  await expect(
    page.getByText(/Controlled execution boundary/).first(),
  ).toBeVisible();
  await expect(editor).toHaveAttribute("contenteditable", "true");
  await page.getByRole("button", { name: "送信", exact: true }).click();
  await expect.poll(() => requests.length).toBe(2);
  assert.equal(requests[1].prompt, requests[0].prompt);
  await page.screenshot({
    path: path.join(output, "screenshots/chat-input.png"),
  });
  assert.deepEqual(errors, []);
  console.log(
    "PASS CHAT: old ModifierEnter preference overridden, empty, IME flags, literal tag completion, Ctrl+Enter multiline payload, Enter, repeat and pending guard. Actual workspace page/backend; follow-up response mocked as failure, no agent execution.",
  );
} catch (error) {
  if (page) {
    await page
      .screenshot({
        path: path.join(output, "screenshots/failure.png"),
        fullPage: true,
      })
      .catch(() => {});
    console.error(
      (
        await page
          .locator("body")
          .innerText()
          .catch(() => "")
      ).slice(0, 6000),
    );
  }
  throw error;
} finally {
  try {
    await browser?.close();
  } finally {
    for (const child of children.reverse()) await stop(child);
    await rm(instance, { recursive: true, force: true });
    console.log(
      "CLEANUP: browser closed, isolated server exited, dedicated instance removed.",
    );
  }
}
