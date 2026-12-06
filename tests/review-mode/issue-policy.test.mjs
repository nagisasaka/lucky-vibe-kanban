import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { chromium, expect } from "@playwright/test";
import { build } from "../build-fixture.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));

test("unknown links and Issue policies use REVIEW while SessionChatBox still sends, queues and steers", async () => {
  const result = await build({
    entryPoints: [`${root}tests/review-mode/issue-policy.fixture.tsx`],
    bundle: true,
    write: false,
    format: "iife",
    jsx: "automatic",
    alias: { "@": `${root}packages/web-core/src`, shared: `${root}shared` },
    nodePaths: [`${root}packages/web-core/node_modules`],
    plugins: [
      {
        name: "fixture-transport",
        setup(builder) {
          builder.onResolve(
            { filter: /\/(remoteApi|useAuth)$/ },
            ({ path }) => ({
              path: path.split("/").at(-1),
              namespace: "fixture",
            }),
          );
          builder.onLoad(
            { filter: /.*/, namespace: "fixture" },
            ({ path }) => ({
              contents:
                path === "useAuth"
                  ? "export const useAuth = () => ({ isSignedIn: true });"
                  : "export const makeRequest = (path, options) => fetch(path, options);",
            }),
          );
        },
      },
    ],
  });

  const browser = await chromium.launch({ args: ["--no-sandbox"] });
  try {
    const page = await browser.newPage();
    await page.clock.install();
    let linkError = true;
    let normalError = false;
    let snapshot = "error";
    const requests = new Set();
    await page.route("http://policy.test/**", (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === "/") {
        return route.fulfill({
          contentType: "text/html",
          body: '<div id="root"></div>',
        });
      }
      if (url.pathname.endsWith("/user_workspaces")) {
        return linkError
          ? route.fulfill({ status: 503, json: { message: "links offline" } })
          : route.fulfill({
              json: {
                workspaces: [
                  {
                    id: "review-workspace",
                    local_workspace_id: "Existing Session",
                    project_id: "project",
                    issue_id: "review",
                  },
                  {
                    id: "ready-workspace",
                    local_workspace_id: "Normal Issue",
                    project_id: "project",
                    issue_id: "normal",
                  },
                ],
              },
            });
      }
      const id = url.searchParams.get("selected_issue_id");
      requests.add(id);
      assert.equal(url.searchParams.get("scope"), "selected");
      if (
        (id === "review" && snapshot === "error") ||
        (id === "normal" && normalError)
      ) {
        return route.fulfill({ status: 503, json: { message: "offline" } });
      }
      return route.fulfill({
        json: {
          issues:
            id === "review" && snapshot === "empty"
              ? []
              : [{ id, review_only: id === "review" }],
        },
      });
    });
    await page.goto("http://policy.test/");
    const failedLinks = page.waitForResponse(
      (response) =>
        response.url().endsWith("/user_workspaces") &&
        response.status() === 503,
    );
    await page.addScriptTag({ content: result.outputFiles[0].text });
    await failedLinks;
    const existing = page.getByRole("region", { name: "Existing Session" });
    const normal = page.getByRole("region", { name: "Normal Issue" });
    const orphan = page.getByRole("region", { name: "Orphan Workspace" });
    await expect(existing.getByLabel("Mode")).toHaveText("review");
    assert.equal(requests.size, 0);
    await existing.getByRole("button", { name: "Steer", exact: true }).click();
    await expect(existing.getByLabel("Action")).toHaveText("steered");
    await existing.getByRole("button", { name: "Queue", exact: true }).click();
    await expect(existing.getByLabel("Action")).toHaveText("queue:review");
    await orphan.getByRole("button", { name: "Send", exact: true }).click();
    await expect(orphan.getByLabel("Action")).toHaveText("send:review");

    linkError = false;
    const failedIssue = page.waitForResponse(
      (response) =>
        response.url().includes("selected_issue_id=review") &&
        response.status() === 503,
    );
    await page.clock.fastForward(31_000);
    await failedIssue;
    for (const composer of [normal, orphan]) {
      await expect(composer.getByLabel("Mode")).toHaveText("code");
      await composer.getByRole("button", { name: "Send", exact: true }).click();
      await expect(composer.getByLabel("Action")).toHaveText("send:code");
    }
    await expect(existing.getByLabel("Mode")).toHaveText("review");
    await existing.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(existing.getByLabel("Action")).toHaveText("stopped");

    snapshot = "empty";
    const emptyIssue = page.waitForResponse(
      (response) =>
        response.url().includes("selected_issue_id=review") && response.ok(),
    );
    await page.clock.fastForward(31_000);
    await emptyIssue;
    await expect(existing.getByLabel("Mode")).toHaveText("review");
    await existing.getByRole("button", { name: "Steer", exact: true }).click();
    await expect(existing.getByLabel("Action")).toHaveText("steered");

    snapshot = "review";
    const recoveredIssue = page.waitForResponse(
      (response) =>
        response.url().includes("selected_issue_id=review") && response.ok(),
    );
    await page.clock.fastForward(31_000);
    await recoveredIssue;
    await expect(existing.getByLabel("Mode")).toHaveText("review");
    await expect(existing.getByText("Saved CODE draft")).toBeVisible();
    normalError = true;
    await page.clock.fastForward(31_000);
    await expect(normal.getByLabel("Mode")).toHaveText("review");
    await normal.getByRole("button", { name: "Send", exact: true }).click();
    await expect(normal.getByLabel("Action")).toHaveText("send:review");
    normalError = false;
    await page.clock.fastForward(31_000);
    await expect(normal.getByLabel("Mode")).toHaveText("code");

    linkError = true;
    const failedLinkRefresh = page.waitForResponse(
      (response) =>
        response.url().endsWith("/user_workspaces") &&
        response.status() === 503,
    );
    await page.clock.fastForward(31_000);
    await failedLinkRefresh;
    await expect(normal.getByLabel("Mode")).toHaveText("review");
    await expect(normal.getByText("Saved CODE draft")).toBeVisible();
    await normal.getByRole("button", { name: "Send", exact: true }).click();
    await expect(normal.getByLabel("Action")).toHaveText("send:review");
    await existing.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(existing.getByLabel("Action")).toHaveText("stopped");
    await existing.getByRole("button", { name: "Steer", exact: true }).click();
    await expect(existing.getByLabel("Action")).toHaveText("steered");

    linkError = false;
    const recoveredLinks = page.waitForResponse(
      (response) =>
        response.url().endsWith("/user_workspaces") && response.ok(),
    );
    await page.clock.fastForward(31_000);
    await recoveredLinks;
    await expect(normal.getByLabel("Mode")).toHaveText("code");
    assert.deepEqual(requests, new Set(["normal", "review"]));
  } finally {
    await browser.close();
  }
});
